//! In the host: starts a plugin's process, does for it what it asks of the
//! plugin API, and calls the callbacks it registers.
//!
//! To the plugin manager a sandboxed plugin looks like a loaded DLL: a
//! descriptor with four lifecycle functions, and callbacks to call. Every
//! one of them is a function here that asks the plugin's process to run the
//! real one. Whatever the process sends is untrusted: it is read as data,
//! checked, and handed to the same host functions a DLL would have called,
//! which apply the plugin's permissions as they always did.

use crate::{
    launch::{self, Container},
    link::{self, Budget, Gone, Link},
    protocol::{self, INTERFACES, host, plugin},
    wire::{Malformed, Reader, Writer},
};
use protoncord_phoenix_api::*;
use std::{
    cell::RefCell,
    ffi::c_void,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError, Weak,
        atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

/// How long a plugin may take over a lifecycle call before it is ended.
/// Shorter than the plugin manager's own patience, so the manager never
/// gives up on a process that is still running.
pub const LIFECYCLE_LIMIT: Duration = Duration::from_millis(4500);
/// How long a plugin may keep Phoenix's UI thread waiting before it is
/// ended: a plugin that hangs must not hang Discord.
const UI_LIMIT: Duration = Duration::from_secs(3);
/// How long an upload hook may keep a message with files waiting: it may
/// read or write a whole file.
const UPLOAD_LIMIT: Duration = Duration::from_secs(20);
/// How long ending a plugin waits for what it had already asked of the
/// host to finish.
const CLOSE_LIMIT: Duration = Duration::from_secs(4);
/// The most a plugin may ask the host to hold for one result.
const LARGEST_RESULT: usize = 64 << 20;
/// The largest attachment a plugin may download through the host: an
/// encrypted bundle's limit.
const LARGEST_DOWNLOAD: usize = 500 << 20;
const LARGEST_COUNT: usize = 4096;
const LARGEST_USB_READ: u32 = 1 << 20;
/// The most a plugin may have the host hold at once in what it has sent
/// and not yet been answered.
const LARGEST_HELD: usize = 1088 << 20;
/// How many of a plugin's threads may each have a link, and so a thread
/// here answering it.
const MOST_LINKS: usize = 64;
/// How many callbacks, and how many tasks and timers, a plugin may have
/// registered at once.
const MOST_HANDLERS: usize = 1024;
const MOST_TASKS: usize = 1024;

static NEXT_OWNER: AtomicU64 = AtomicU64::new(2);

/// What starting a plugin's process takes.
pub struct Options<'a> {
    /// The plugin process's program, installed beside the host.
    pub runner: &'a Path,
    /// The plugin's DLL.
    pub library: &'a Path,
    /// Names the plugin's container: one per plugin, the same every run.
    pub container: &'a str,
    /// What the plugin may read and run, besides Windows itself.
    pub readable: &'a [&'a Path],
    /// What the plugin may change: its own data folder.
    pub writable: &'a [&'a Path],
    /// Folders inside those that it may not reach: what the host keeps
    /// there for it.
    pub private: &'a [&'a Path],
    /// The environment variables it is started with, besides the two
    /// Windows needs it to have.
    pub environment: &'a [(String, std::ffi::OsString)],
    /// The thread that must never be kept waiting; 0 for none.
    pub ui_thread: u32,
    /// The most memory the plugin may use, in bytes.
    pub memory: usize,
    /// How long it may take over a lifecycle call: [`LIFECYCLE_LIMIT`].
    pub patience: Duration,
    /// Called once, from another thread, when the process has ended.
    pub on_exit: Box<dyn Fn() + Send + Sync>,
}

/// A callback the plugin registered, as the host holds it: which process,
/// and the addresses it gave, which mean something only there.
struct Remote {
    sandbox: Weak<Inner>,
    functions: [u64; 2],
    drop_user: u64,
    user: u64,
}

/// The plugin's descriptor, rebuilt in the host from what the process said.
struct Described {
    _text: Vec<String>,
    _capabilities: Vec<PcStr>,
    descriptor: PluginDescriptorV1,
}

// SAFETY: the descriptor points only into the strings stored beside it,
// which are never changed.
unsafe impl Send for Described {}
unsafe impl Sync for Described {}

struct Inner {
    owner: u64,
    process: launch::Process,
    /// Asks the process to answer a new link.
    control: Mutex<Link>,
    gone: AtomicBool,
    reason: Mutex<Option<String>>,
    /// The host's table for this plugin, once `init` has been given it.
    api: AtomicPtr<HostApiV1>,
    tables: [AtomicPtr<c_void>; INTERFACES.len()],
    /// Callbacks with no drop of their own, kept for as long as the process.
    handlers: Mutex<Vec<Box<Remote>>>,
    described: OnceLock<Box<Described>>,
    /// How many of the plugin's calls the host is in the middle of, and
    /// whether it has stopped taking them.
    answering: Mutex<(usize, bool)>,
    answered: Condvar,
    /// What everything the process sends is counted against.
    budget: Arc<Budget>,
    /// How many links the process has asked for and still holds.
    links: AtomicUsize,
    /// How many tasks and timers it has running or waiting.
    tasks: AtomicUsize,
    ui_thread: u32,
    patience: Duration,
    on_exit: Box<dyn Fn() + Send + Sync>,
}

/// A plugin running in its own process.
#[derive(Clone)]
pub struct Sandbox(Arc<Inner>);

thread_local! {
    /// The sandbox this thread last asked for a descriptor: the one its
    /// next `init` is for, when the caller names none.
    static DESCRIBED: std::cell::Cell<*const Inner> = const { std::cell::Cell::new(null()) };
    /// This thread's own link to each plugin process it has called.
    static LINKS: RefCell<Vec<(u64, Weak<Inner>, Rc<Link>)>> = const { RefCell::new(Vec::new()) };
}

struct Watch {
    deadline: Instant,
    limit: Duration,
    token: u64,
    sandbox: Weak<Inner>,
}

struct Watchdog {
    watched: Mutex<Vec<Watch>>,
    changed: Condvar,
    next: AtomicU64,
}

/// Ends a process that keeps a call waiting past its limit, which also
/// ends the wait: the link breaks.
fn watchdog() -> &'static Watchdog {
    static WATCHDOG: OnceLock<&'static Watchdog> = OnceLock::new();
    WATCHDOG.get_or_init(|| {
        let watchdog: &'static Watchdog = Box::leak(Box::new(Watchdog {
            watched: Mutex::new(Vec::new()),
            changed: Condvar::new(),
            next: AtomicU64::new(1),
        }));
        let _ = thread::Builder::new()
            .name("plugin-watchdog".into())
            .stack_size(64 * 1024)
            .spawn(move || {
            let mut watched = watchdog.watched.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                let now = Instant::now();
                while let Some(at) = watched.iter().position(|watch| watch.deadline <= now) {
                    let late = watched.swap_remove(at);
                    if let Some(sandbox) = late.sandbox.upgrade() {
                        sandbox.kill(&format!(
                            "it did not answer within {} ms and was stopped",
                            late.limit.as_millis()
                        ));
                    }
                }
                watched = match watched.iter().map(|watch| watch.deadline).min() {
                    Some(next) => {
                        watchdog
                            .changed
                            .wait_timeout(watched, next.saturating_duration_since(now))
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                    None => watchdog.changed.wait(watched).unwrap_or_else(PoisonError::into_inner),
                };
            }
        });
        watchdog
    })
}

struct Watching(u64);

impl Watching {
    fn start(sandbox: &Arc<Inner>, limit: Duration) -> Self {
        let watchdog = watchdog();
        let token = watchdog.next.fetch_add(1, Ordering::Relaxed);
        watchdog.watched.lock().unwrap_or_else(PoisonError::into_inner).push(Watch {
            deadline: Instant::now() + limit,
            limit,
            token,
            sandbox: Arc::downgrade(sandbox),
        });
        watchdog.changed.notify_one();
        Self(token)
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        watchdog()
            .watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|watch| watch.token != self.0);
    }
}

/// Runs a function the host calls, so that nothing it does can unwind into
/// the host's caller.
fn contained<T>(otherwise: T, call: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or(otherwise)
}

/// What a host function wrote to a sink, gathered into one value.
struct Gathered<T>(T);

impl Gathered<String> {
    unsafe extern "C" fn text(context: *mut c_void, value: PcStr) {
        // SAFETY: `context` is the `Gathered` the sink was made from, and
        // the host lends `value` for this call.
        unsafe {
            if let Ok(value) = value.as_str() {
                (*context.cast::<Self>()).0.push_str(value);
            }
        }
    }

    fn sink(&mut self) -> TextSinkV1 {
        TextSinkV1 { context: (&raw mut *self).cast(), write: Self::text }
    }
}

impl Gathered<Vec<u8>> {
    unsafe extern "C" fn bytes(context: *mut c_void, value: PcBytes) {
        // SAFETY: as in `text`.
        unsafe {
            if let Ok(value) = value.as_slice() {
                (*context.cast::<Self>()).0.extend_from_slice(value);
            }
        }
    }

    fn sink(&mut self) -> BytesSinkV1 {
        BytesSinkV1 { context: (&raw mut *self).cast(), write: Self::bytes }
    }
}

type Feature = (u32, u32, u32, String, String);

unsafe extern "C" fn gather_feature(user: *mut c_void, feature: *const FeatureInfoV1) -> Status {
    // SAFETY: `user` is the list below, and the host lends a whole
    // `FeatureInfoV1` for this call.
    unsafe {
        let (features, feature) = (&mut *user.cast::<Vec<Feature>>(), &*feature);
        let (Ok(name), Ok(reason)) = (feature.name.as_str(), feature.reason.as_str()) else {
            return ERROR;
        };
        features.push((feature.kind, feature.state, feature.interface_version, name.into(), reason.into()));
    }
    OK
}

unsafe extern "C" fn gather_key(user: *mut c_void, key: PcBytes) -> Status {
    // SAFETY: `user` is the list below, and the host lends the key.
    unsafe {
        let Ok(key) = key.as_slice() else { return ERROR };
        (*user.cast::<Vec<Vec<u8>>>()).push(key.to_vec());
    }
    OK
}

fn read_items<'a>(call: &mut Reader<'a>) -> Result<Vec<SettingsItemV1>, Malformed> {
    let count = call.count(21)?;
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        items.push(SettingsItemV1 {
            struct_size: size_of::<SettingsItemV1>() as u32,
            kind: call.u32()?,
            id: PcStr::from_borrowed(call.str()?),
            title: PcStr::from_borrowed(call.str()?),
            subtitle: PcStr::from_borrowed(call.str()?),
            label: PcStr::from_borrowed(call.str()?),
            checked: call.u8()?,
            reserved: [0; 7],
        });
    }
    Ok(items)
}

impl Inner {
    fn kill(&self, reason: &str) {
        self.reason
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(|| reason.to_owned());
        self.gone.store(true, Ordering::Release);
        self.process.kill();
    }

    /// Ends the process and stops answering it, once the calls it had
    /// already made are done. From then on the host may free what it lent
    /// the plugin. False if one of those calls would not finish.
    fn close(&self, reason: &str) -> bool {
        self.kill(reason);
        let mut answering = self.answering.lock().unwrap_or_else(PoisonError::into_inner);
        answering.1 = true;
        let until = Instant::now() + CLOSE_LIMIT;
        while answering.0 > 0 {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            answering = self.answered.wait_timeout(answering, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }

    /// The limit on a call made from the current thread, if it has one.
    fn patience(&self) -> Option<Duration> {
        // SAFETY: plain call.
        (self.ui_thread != 0 && unsafe { GetCurrentThreadId() } == self.ui_thread).then_some(UI_LIMIT)
    }

    /// A link of this thread's own to the process, answered there by a
    /// thread that serves nothing else.
    fn connect(self: &Arc<Self>) -> Result<Rc<Link>, Gone> {
        let (near, far) = Link::new().map_err(|_| Gone)?;
        let (read, write) = far.give(self.process.handle()).map_err(|_| Gone)?;
        let mut request = link::request(plugin::SERVE);
        request.u64(read).u64(write);
        let reply = self
            .control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .call(self.owner, request, &|_, _, _| Err(Malformed))?;
        if Reader::new(&reply).u8()? != 1 {
            return Err(Gone);
        }
        Ok(Rc::new(near.limited(&self.budget)))
    }

    /// Calls the plugin's process: down the link this thread is answering
    /// it on, so the plugin thread waiting there runs the call, or else
    /// down this thread's own.
    fn call(self: &Arc<Self>, request: Writer, limit: Option<Duration>) -> Result<Vec<u8>, Gone> {
        if self.gone.load(Ordering::Acquire) {
            return Err(Gone);
        }
        let _watching = limit.map(|limit| Watching::start(self, limit));
        let serve = |method: u16, call: &mut Reader<'_>, reply: &mut Writer| self.serve(method, call, reply);
        let mut request = Some(request);
        if let Some(reply) = link::if_serving(self.owner, |link| {
            link.call(self.owner, request.take().expect("unsent"), &serve)
        }) {
            return self.heard(reply);
        }
        let own = match LINKS
            .try_with(|links| {
                let mut links = links.borrow_mut();
                if let Some((_, _, link)) = links.iter().find(|(owner, _, _)| *owner == self.owner) {
                    return Ok(Rc::clone(link));
                }
                links.retain(|(_, sandbox, _)| {
                    sandbox.upgrade().is_some_and(|sandbox| !sandbox.gone.load(Ordering::Acquire))
                });
                let link = self.connect()?;
                links.push((self.owner, Arc::downgrade(self), Rc::clone(&link)));
                Ok(link)
            })
            .unwrap_or(Err(Gone))
        {
            Ok(own) => own,
            Err(Gone) => return self.heard(Err(Gone)),
        };
        self.heard(own.call(self.owner, request.take().expect("unsent"), &serve))
    }

    /// A call's result. One that broke off leaves its link saying nothing
    /// that can be relied on, so the process is ended with it.
    fn heard(&self, reply: Result<Vec<u8>, Gone>) -> Result<Vec<u8>, Gone> {
        if reply.is_err() {
            self.kill(if self.process.wait(0).is_some() {
                "it stopped unexpectedly"
            } else {
                "it did not answer the host as a plugin does and was stopped"
            });
        }
        reply
    }

    fn ask(
        self: &Arc<Self>,
        method: u16,
        limit: Option<Duration>,
        build: impl FnOnce(&mut Writer),
    ) -> Result<Vec<u8>, Gone> {
        let mut request = link::request(method);
        build(&mut request);
        self.call(request, limit)
    }

    /// The host's table for one interface, once the plugin has asked for it
    /// and been allowed it.
    fn table<T>(&self, index: usize) -> Option<&T> {
        let table = self.tables[index].load(Ordering::Acquire);
        // SAFETY: the host handed out this table for this interface, and
        // keeps it for as long as the plugin is loaded.
        (!table.is_null()).then(|| unsafe { &*table.cast::<T>() })
    }

    /// Calls into one of the host's tables, or refuses.
    fn with<T>(&self, index: usize, call: impl FnOnce(&T) -> Status) -> Status {
        self.table(index).map_or(DENIED, call)
    }

    /// Keeps a callback the plugin registered, and returns what the host is
    /// to call it with. A plugin that has registered more than any plugin
    /// has a use for is ended: each one is kept for as long as it runs.
    fn remember(self: &Arc<Self>, functions: [u64; 2], user: u64) -> *mut c_void {
        let mut remote = Box::new(Remote { sandbox: Arc::downgrade(self), functions, drop_user: 0, user });
        let pointer = (&raw mut *remote).cast();
        let mut handlers = self.handlers.lock().unwrap_or_else(PoisonError::into_inner);
        if handlers.len() >= MOST_HANDLERS {
            drop(handlers);
            self.kill("it registered more callbacks than a plugin may and was stopped");
            // Never called: the registration below is for a process that
            // is already gone.
            return Box::into_raw(remote).cast();
        }
        handlers.push(remote);
        pointer
    }

    /// Does what the plugin's process asks. Everything in `call` is the
    /// plugin's word and nothing more.
    fn serve(self: &Arc<Self>, method: u16, call: &mut Reader<'_>, reply: &mut Writer) -> Result<(), Malformed> {
        {
            let mut answering = self.answering.lock().unwrap_or_else(PoisonError::into_inner);
            if answering.1 {
                // The plugin is over; what it had from the host may be too.
                reply.i32(INVALID_STATE);
                return Ok(());
            }
            answering.0 += 1;
        }
        // The host's own calls are on this thread's stack beneath each of
        // these, and a plugin decides how many there are.
        let result = if link::depth() >= link::DEEPEST {
            Err(Malformed)
        } else {
            contained(Err(Malformed), || self.answer(method, call, reply))
        };
        self.answering.lock().unwrap_or_else(PoisonError::into_inner).0 -= 1;
        self.answered.notify_all();
        if result.is_err() {
            self.kill("it sent the host something that is not a plugin API call and was stopped");
        }
        result
    }

    fn answer(self: &Arc<Self>, method: u16, call: &mut Reader<'_>, reply: &mut Writer) -> Result<(), Malformed> {
        let api = self.api.load(Ordering::Acquire);
        if api.is_null() {
            // Nothing of the API exists before `init`.
            reply.i32(INVALID_STATE);
            return Ok(());
        }
        // SAFETY: the host's table outlives the plugin it was made for.
        let api = unsafe { &*api };
        // A result the plugin gave room for: a status, the size needed,
        // and the bytes when they fit.
        let buffered = |call: &mut Reader<'_>,
                        reply: &mut Writer,
                        fill: &dyn Fn(*mut u8, usize, *mut usize) -> Status|
         -> Result<(), Malformed> {
            let capacity = (call.u64()? as usize).min(LARGEST_RESULT);
            // Room the plugin asks the host to make counts as held for it.
            let _held = self.budget.reserve(capacity).map_err(|_| Malformed)?;
            let mut buffer = vec![0u8; capacity];
            let mut required = 0usize;
            let output = if capacity == 0 { null_mut() } else { buffer.as_mut_ptr() };
            let status = fill(output, capacity, &mut required);
            reply.i32(status).u64(required as u64);
            reply.bytes(if status == OK { &buffer[..required.min(capacity)] } else { &[] });
            // It may have been a secret.
            for byte in &mut buffer {
                // SAFETY: every byte of the buffer is writable.
                unsafe { std::ptr::write_volatile(byte, 0) };
            }
            Ok(())
        };
        // SAFETY (for every call below): each function is called through
        // the table the host gave this plugin, with that table's context,
        // and is lent only values that live until it returns.
        match method {
            host::LOG => {
                let (level, message) = (call.i32()?, call.str()?);
                unsafe { (api.log)(api.context, LogLevel(level), PcStr::from_borrowed(message)) };
            }
            host::DATA_DIR => buffered(call, reply, &|output, capacity, required| unsafe {
                (api.data_dir)(api.context, output, capacity, required)
            })?,
            host::INTERFACE => {
                let (name, minimum) = (call.str()?, call.u32()?);
                let mut table = null();
                let status =
                    unsafe { (api.get_interface)(api.context, PcStr::from_borrowed(name), minimum, &mut table) };
                if status == OK
                    && let Some(index) = INTERFACES.iter().position(|known| *known == name)
                {
                    self.tables[index].store(table.cast_mut(), Ordering::Release);
                }
                reply.i32(status);
            }
            host::WINDOW_SET_BORDER => {
                let color = call.u32()?;
                reply.i32(self.with(protocol::WINDOW, |table: &WindowApiV1| unsafe {
                    (table.set_border_color)(table.context, color)
                }));
            }
            host::WINDOW_RESET_BORDER => {
                reply.i32(self.with(protocol::WINDOW, |table: &WindowApiV1| unsafe {
                    (table.reset_border_color)(table.context)
                }));
            }
            host::SETTINGS_PUBLISH_PAGE => {
                let (title, description) = (call.str()?, call.str()?);
                reply.i32(self.with(protocol::SETTINGS, |table: &SettingsApiV1| unsafe {
                    (table.publish_page)(table.context, PcStr::from_borrowed(title), PcStr::from_borrowed(description))
                }));
            }
            host::SETTINGS_SET_ITEMS => {
                let items = read_items(call)?;
                reply.i32(self.with(protocol::SETTINGS, |table: &SettingsApiV1| unsafe {
                    (table.set_items)(table.context, items.as_ptr(), items.len())
                }));
            }
            host::SETTINGS_SET_HANDLER => {
                let (handler, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::SETTINGS, |table: &SettingsApiV1| unsafe {
                    if handler == 0 {
                        (table.set_handler)(table.context, None, null_mut())
                    } else {
                        (table.set_handler)(table.context, Some(remote_ui_event), self.remember([handler, 0], user))
                    }
                }));
            }
            host::SETTINGS_SET_COMPOSER => {
                let (channel, state, tooltip) = (call.u64()?, call.u32()?, call.str()?);
                reply.i32(self.with(protocol::SETTINGS, |table: &SettingsApiV1| unsafe {
                    (table.set_composer)(table.context, channel, state, PcStr::from_borrowed(tooltip))
                }));
            }
            host::SETTINGS_SET_COMPOSER_ICON => {
                let icon = call.str()?;
                reply.i32(self.with(protocol::SETTINGS, |table: &SettingsApiV1| unsafe {
                    (table.set_composer_icon)(table.context, PcStr::from_borrowed(icon))
                }));
            }
            host::SETTINGS_INPUT_TEXT => {
                let (id, channel) = (call.str()?, call.u64()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::SETTINGS, |table: &SettingsApiV1| unsafe {
                    (table.input_text)(table.context, PcStr::from_borrowed(id), channel, &sink)
                });
                reply.i32(status).str(&output.0);
                // What was typed may be a key.
                erase(output.0.into_bytes());
            }
            host::SETTINGS_SET_COMPOSER_MENU => {
                let (channel, title, subtitle) = (call.u64()?, call.str()?, call.str()?);
                let items = read_items(call)?;
                reply.i32(self.with(protocol::SETTINGS, |table: &SettingsApiV1| unsafe {
                    (table.set_composer_menu)(
                        table.context,
                        channel,
                        PcStr::from_borrowed(title),
                        PcStr::from_borrowed(subtitle),
                        items.as_ptr(),
                        items.len(),
                    )
                }));
            }
            host::FEATURES_LIST | host::FEATURES_GET => {
                let name = if method == host::FEATURES_GET { Some(call.str()?) } else { None };
                let mut features: Vec<Feature> = Vec::new();
                let user = (&raw mut features).cast();
                let status = self.with(protocol::FEATURES, |table: &FeaturesApiV1| unsafe {
                    match name {
                        Some(name) => {
                            (table.get)(table.context, PcStr::from_borrowed(name), Some(gather_feature), user)
                        }
                        None => (table.list)(table.context, Some(gather_feature), user),
                    }
                });
                reply.i32(status).u32(features.len() as u32);
                for (kind, state, interface_version, name, reason) in &features {
                    reply.u32(*kind).u32(*state).u32(*interface_version).str(name).str(reason);
                }
            }
            host::TASKS_SPAWN | host::TASKS_TIMER => {
                let spec = if method == host::TASKS_TIMER {
                    Some(TimerSpecV1 {
                        struct_size: size_of::<TimerSpecV1>() as u32,
                        version: call.u32()?,
                        lane: call.u32()?,
                        flags: call.u32()?,
                        delay_ms: call.u64()?,
                        interval_ms: call.u64()?,
                    })
                } else {
                    None
                };
                let lane = if spec.is_none() { call.u32()? } else { 0 };
                let (task, drop_user, user) = (call.u64()?, call.u64()?, call.u64()?);
                let mut op = INVALID_OP;
                let status = self.with(protocol::TASKS, |table: &TasksApiV1| {
                    if self.tasks.fetch_add(1, Ordering::AcqRel) >= MOST_TASKS {
                        self.tasks.fetch_sub(1, Ordering::AcqRel);
                        return ERROR;
                    }
                    let remote = Box::into_raw(Box::new(Remote {
                        sandbox: Arc::downgrade(self),
                        functions: [task, 0],
                        drop_user,
                        user,
                    }));
                    let run: Option<TaskFn> = (task != 0).then_some(remote_task as TaskFn);
                    let status = unsafe {
                        match &spec {
                            Some(spec) => {
                                (table.timer)(table.context, spec, run, Some(remote_drop), remote.cast(), &mut op)
                            }
                            None => (table.spawn)(table.context, lane, run, Some(remote_drop), remote.cast(), &mut op),
                        }
                    };
                    if status != OK {
                        // The host did not take it, and the plugin keeps
                        // what it registered.
                        drop(unsafe { Box::from_raw(remote) });
                        self.tasks.fetch_sub(1, Ordering::AcqRel);
                    }
                    status
                });
                reply.i32(status).u64(op);
            }
            host::TASKS_CANCEL => {
                let op = call.u64()?;
                reply.i32(self.with(protocol::TASKS, |table: &TasksApiV1| unsafe { (table.cancel)(table.context, op) }));
            }
            host::STORAGE_BEGIN => {
                let (namespace, mode) = (call.str()?, call.u32()?);
                let mut handle = INVALID_HANDLE;
                let status = self.with(protocol::STORAGE, |table: &StorageApiV1| unsafe {
                    (table.begin)(table.context, PcStr::from_borrowed(namespace), mode, &mut handle)
                });
                reply.i32(status).u64(handle);
            }
            host::STORAGE_GET => {
                let (handle, key) = (call.u64()?, call.bytes()?);
                buffered(call, reply, &|output, capacity, required| {
                    self.with(protocol::STORAGE, |table: &StorageApiV1| unsafe {
                        (table.get)(table.context, handle, PcBytes::from_borrowed(key), output, capacity, required)
                    })
                })?;
            }
            host::STORAGE_PUT => {
                let (handle, key, value) = (call.u64()?, call.bytes()?, call.bytes()?);
                reply.i32(self.with(protocol::STORAGE, |table: &StorageApiV1| unsafe {
                    (table.put)(table.context, handle, PcBytes::from_borrowed(key), PcBytes::from_borrowed(value))
                }));
            }
            host::STORAGE_DELETE => {
                let (handle, key) = (call.u64()?, call.bytes()?);
                reply.i32(self.with(protocol::STORAGE, |table: &StorageApiV1| unsafe {
                    (table.delete_key)(table.context, handle, PcBytes::from_borrowed(key))
                }));
            }
            host::STORAGE_LIST_PREFIX => {
                let (handle, prefix) = (call.u64()?, call.bytes()?);
                let mut keys: Vec<Vec<u8>> = Vec::new();
                let user = (&raw mut keys).cast();
                let status = self.with(protocol::STORAGE, |table: &StorageApiV1| unsafe {
                    (table.list_prefix)(table.context, handle, PcBytes::from_borrowed(prefix), Some(gather_key), user)
                });
                reply.i32(status).u32(keys.len() as u32);
                for key in &keys {
                    reply.bytes(key);
                }
            }
            host::STORAGE_COMMIT | host::STORAGE_ABORT => {
                let handle = call.u64()?;
                reply.i32(self.with(protocol::STORAGE, |table: &StorageApiV1| unsafe {
                    if method == host::STORAGE_COMMIT {
                        (table.commit)(table.context, handle)
                    } else {
                        (table.abort)(table.context, handle)
                    }
                }));
            }
            host::SECRETS_PROTECT | host::SECRETS_UNPROTECT => {
                let (purpose, input) = (call.str()?, call.bytes()?);
                buffered(call, reply, &|output, capacity, required| {
                    self.with(protocol::SECRETS, |table: &SecretsApiV1| unsafe {
                        let run = if method == host::SECRETS_PROTECT { table.protect } else { table.unprotect };
                        run(
                            table.context,
                            PcStr::from_borrowed(purpose),
                            PcBytes::from_borrowed(input),
                            output,
                            capacity,
                            required,
                        )
                    })
                })?;
            }
            host::MESSAGING_ACCOUNT => {
                let mut account = 0u64;
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.account)(table.context, &mut account)
                });
                reply.i32(status).u64(account);
            }
            host::MESSAGING_RECIPIENTS | host::MESSAGING_RECIPIENTS_AS => {
                let account = if method == host::MESSAGING_RECIPIENTS_AS { Some(call.u64()?) } else { None };
                let (channel, capacity) = (call.u64()?, (call.u64()? as usize).min(LARGEST_COUNT));
                let (mut group, mut required) = (0u8, 0usize);
                let mut ids = vec![0u64; capacity];
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    let (context, ids) = (table.context, ids.as_mut_ptr());
                    match account {
                        Some(account) => {
                            (table.recipients_as)(context, account, channel, &mut group, ids, capacity, &mut required)
                        }
                        None => (table.recipients)(context, channel, &mut group, ids, capacity, &mut required),
                    }
                });
                let known = if status == OK { required.min(capacity) } else { 0 };
                reply.i32(status).u8(group).u64(required as u64).u32(known as u32);
                for id in &ids[..known] {
                    reply.u64(*id);
                }
            }
            host::MESSAGING_SET_PROTECTED => {
                let (account, channel, protected) = (call.u64()?, call.u64()?, call.u8()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.set_protected)(table.context, account, channel, protected)
                }));
            }
            host::MESSAGING_IS_PROTECTED => {
                let (account, channel) = (call.u64()?, call.u64()?);
                let mut protected = 0u8;
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.is_protected)(table.context, account, channel, &mut protected)
                });
                reply.i32(status).u64(u64::from(protected));
            }
            host::MESSAGING_SET_ENCRYPTOR
            | host::MESSAGING_SET_DECRYPTOR
            | host::MESSAGING_SET_PROJECTOR
            | host::MESSAGING_SET_NOTIFICATION_PREVIEW
            | host::MESSAGING_SET_FILE_SEALER => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    match method {
                        host::MESSAGING_SET_ENCRYPTOR => {
                            (table.set_encryptor)(table.context, set.then_some(remote_encrypt as EncryptFn), user)
                        }
                        host::MESSAGING_SET_DECRYPTOR => {
                            (table.set_decryptor)(table.context, set.then_some(remote_decrypt as DecryptFn), user)
                        }
                        host::MESSAGING_SET_PROJECTOR => {
                            (table.set_projector)(table.context, set.then_some(remote_rewrite as ProjectFn), user)
                        }
                        host::MESSAGING_SET_NOTIFICATION_PREVIEW => (table.set_notification_preview)(
                            table.context,
                            set.then_some(remote_notification_preview as NotificationPreviewFn),
                            user,
                        ),
                        _ => (table.set_file_sealer)(
                            table.context,
                            set.then_some(remote_seal_files as SealFilesFn),
                            user,
                        ),
                    }
                }));
            }
            host::MESSAGING_SET_FORWARDER => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    (table.set_forwarder)(table.context, set.then_some(remote_forward as ForwardFn), user)
                }));
            }
            host::MESSAGING_SET_EDIT_SEALER => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    (table.set_edit_sealer)(table.context, set.then_some(remote_seal_edit as SealEditFn), user)
                }));
            }
            host::MESSAGING_SET_FILE_PREPARER => {
                let (prepare, finish, user) = (call.u64()?, call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    let user = if prepare != 0 && finish != 0 { self.remember([finish, prepare], user) } else { null_mut() };
                    (table.set_file_preparer)(
                        table.context,
                        (prepare != 0).then_some(remote_prepare_files as SealFilesFn),
                        (finish != 0).then_some(remote_rewrite as EditFn),
                        user,
                    )
                }));
            }
            host::MESSAGING_SET_EDITOR => {
                let (open, seal, user) = (call.u64()?, call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    let user = if open != 0 || seal != 0 { self.remember([seal, open], user) } else { null_mut() };
                    (table.set_editor)(
                        table.context,
                        (open != 0).then_some(remote_open_edit as EditFn),
                        (seal != 0).then_some(remote_rewrite as EditFn),
                        user,
                    )
                }));
            }
            host::MESSAGING_POST => {
                let (channel, message) = (call.u64()?, call.str()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.post)(table.context, channel, PcStr::from_borrowed(message))
                }));
            }
            host::MESSAGING_POST_AS => {
                let (account, channel, message) = (call.u64()?, call.u64()?, call.str()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.post_as)(table.context, account, channel, PcStr::from_borrowed(message))
                }));
            }
            host::MESSAGING_CHANNEL_INFO_AS => {
                let (account, channel) = (call.u64()?, call.u64()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.channel_info_as)(table.context, account, channel, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::MESSAGING_ATTACHMENTS => {
                let (channel, message) = (call.u64()?, call.u64()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.attachments)(table.context, channel, message, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::MESSAGING_FETCH | host::MESSAGING_CHANNEL_INFO => {
                let channel = call.u64()?;
                let after = if method == host::MESSAGING_FETCH { call.u64()? } else { 0 };
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    if method == host::MESSAGING_FETCH {
                        (table.fetch)(table.context, channel, after, &sink)
                    } else {
                        (table.channel_info)(table.context, channel, &sink)
                    }
                });
                reply.i32(status).str(&output.0);
            }
            host::MESSAGING_REVEAL => {
                let (envelope, plaintext) = (call.str()?, call.str()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.reveal)(table.context, PcStr::from_borrowed(envelope), PcStr::from_borrowed(plaintext))
                }));
            }
            host::MESSAGING_POST_FILE => {
                let (channel, message, filename, data) = (call.u64()?, call.str()?, call.str()?, call.bytes()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.post_file)(
                        table.context,
                        channel,
                        PcStr::from_borrowed(message),
                        PcStr::from_borrowed(filename),
                        PcBytes::from_borrowed(data),
                    )
                }));
            }
            host::MESSAGING_DOWNLOAD_ATTACHMENT => {
                let (channel, attachment, url) = (call.u64()?, call.u64()?, call.str()?);
                let max_bytes = (call.u64()? as usize).min(LARGEST_DOWNLOAD);
                let mut output = Gathered(Vec::new());
                let sink = output.sink();
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.download_attachment)(
                        table.context,
                        channel,
                        attachment,
                        PcStr::from_borrowed(url),
                        max_bytes,
                        &sink,
                    )
                });
                reply.i32(status).bytes(&output.0);
            }
            host::MESSAGING_SERVE_MEDIA => {
                let (channel, message, index) = (call.u64()?, call.u64()?, call.u64()? as usize);
                let (name, mime, data) = (call.str()?, call.str()?, call.bytes()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.serve_media)(
                        table.context,
                        channel,
                        message,
                        index,
                        PcStr::from_borrowed(name),
                        PcStr::from_borrowed(mime),
                        PcBytes::from_borrowed(data),
                        &sink,
                    )
                });
                reply.i32(status).str(&output.0);
            }
            host::MESSAGING_INVALIDATE_PROJECTIONS => {
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.invalidate_projections)(table.context)
                }));
            }
            host::MESSAGING_OPEN_SEALED => {
                let (channel, attachment, url, size) = (call.u64()?, call.u64()?, call.str()?, call.u64()? as usize);
                let (key, nonce, aad) = (call.bytes()?, call.bytes()?, call.bytes()?);
                let prefix = (call.u64()? as usize).min(protoncord_phoenix_api::MAX_OPENED_PREFIX);
                let mut output = Gathered(Vec::new());
                let sink = output.sink();
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.open_sealed)(
                        table.context,
                        channel,
                        attachment,
                        PcStr::from_borrowed(url),
                        size,
                        PcBytes::from_borrowed(key),
                        PcBytes::from_borrowed(nonce),
                        PcBytes::from_borrowed(aad),
                        prefix,
                        &sink,
                    )
                });
                reply.i32(status).bytes(&output.0);
                // What it holds is the start of a decrypted file.
                erase(std::mem::take(&mut output.0));
            }
            host::MESSAGING_SERVE_OPENED => {
                let (handle, message, index, offset) = (call.u64()?, call.u64()?, call.u64()? as usize, call.u64()? as usize);
                let (name, mime) = (call.str()?, call.str()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.serve_opened)(
                        table.context,
                        handle,
                        message,
                        index,
                        offset,
                        PcStr::from_borrowed(name),
                        PcStr::from_borrowed(mime),
                        &sink,
                    )
                });
                reply.i32(status).str(&output.0);
            }
            host::MESSAGING_DISCARD_OPENED => {
                let handle = call.u64()?;
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.discard_opened)(table.context, handle)
                }));
            }
            host::MESSAGING_REPROJECT => {
                let (channel, message) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::MESSAGING, |table: &MessagingApiV1| unsafe {
                    (table.reproject)(table.context, channel, message)
                }));
            }
            host::TRANSLATION_SET_HANDLER => {
                let (handler, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::TRANSLATION, |table: &TranslationApiV1| unsafe {
                    if handler == 0 {
                        (table.set_handler)(table.context, None, null_mut())
                    } else {
                        (table.set_handler)(table.context, Some(remote_translate), self.remember([handler, 0], user))
                    }
                }));
            }
            host::TRANSLATION_ACTIVE => {
                let request = call.u64()?;
                reply.i32(self.with(protocol::TRANSLATION, |table: &TranslationApiV1| unsafe {
                    (table.active)(table.context, request)
                }));
            }
            host::TRANSLATION_FINISH => {
                let (request, translated) = (call.u64()?, call.str()?);
                reply.i32(self.with(protocol::TRANSLATION, |table: &TranslationApiV1| unsafe {
                    (table.finish)(table.context, request, PcStr::from_borrowed(translated))
                }));
            }
            host::QUESTS_HIDE_BAR => {
                let hidden = call.u8()?;
                reply.i32(self.with(protocol::QUESTS, |table: &QuestsApiV1| unsafe {
                    (table.hide_bar)(table.context, hidden)
                }));
            }
            host::QUESTS_ACCOUNT => {
                let mut account = 0u64;
                let status = self.with(protocol::QUESTS, |table: &QuestsApiV1| unsafe {
                    (table.account)(table.context, &mut account)
                });
                reply.i32(status).u64(account);
            }
            host::QUESTS_REQUEST => {
                let (account, verb, path, body) = (call.u64()?, call.str()?, call.str()?, call.str()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let mut answered = 0u32;
                let status = self.with(protocol::QUESTS, |table: &QuestsApiV1| unsafe {
                    (table.request)(
                        table.context,
                        account,
                        PcStr::from_borrowed(verb),
                        PcStr::from_borrowed(path),
                        PcStr::from_borrowed(body),
                        &mut answered,
                        &sink,
                    )
                });
                reply.i32(status).u32(answered).str(&output.0);
            }
            host::QUESTS_CONFIGURE | host::QUESTS_PUBLISH => {
                let json = call.str()?;
                reply.i32(self.with(protocol::QUESTS, |table: &QuestsApiV1| unsafe {
                    let run = if method == host::QUESTS_CONFIGURE { table.configure } else { table.publish };
                    run(table.context, PcStr::from_borrowed(json))
                }));
            }
            host::QUESTS_NOTIFY => {
                let (title, body, sound, volume) = (call.str()?, call.str()?, call.str()?, call.u32()?);
                reply.i32(self.with(protocol::QUESTS, |table: &QuestsApiV1| unsafe {
                    (table.notify)(
                        table.context,
                        PcStr::from_borrowed(title),
                        PcStr::from_borrowed(body),
                        PcStr::from_borrowed(sound),
                        volume,
                    )
                }));
            }
            host::SPOTIFY_CONFIGURE => {
                let flags = call.u32()?;
                reply.i32(self.with(protocol::SPOTIFY, |table: &SpotifyApiV1| unsafe {
                    (table.configure)(table.context, flags)
                }));
            }
            host::REQUESTS_SET_RULES => {
                let count = call.count(8)?;
                let mut routes = Vec::with_capacity(count);
                for _ in 0..count {
                    routes.push((call.u32()?, call.str()?));
                }
                let rules: Vec<RequestRuleV1> = routes
                    .iter()
                    .map(|&(action, route)| RequestRuleV1 {
                        struct_size: size_of::<RequestRuleV1>() as u32,
                        action,
                        route: PcStr::from_borrowed(route),
                    })
                    .collect();
                reply.i32(self.with(protocol::REQUESTS, |table: &RequestsApiV1| unsafe {
                    (table.set_rules)(table.context, rules.as_ptr(), rules.len())
                }));
            }
            host::THEME_READ => {
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::THEME, |table: &ThemeApiV1| unsafe {
                    (table.read)(table.context, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::THEME_SELECT => {
                let theme = call.str()?;
                reply.i32(self.with(protocol::THEME, |table: &ThemeApiV1| unsafe {
                    (table.select)(table.context, PcStr::from_borrowed(theme))
                }));
            }
            host::THEME_COLOR => {
                let token = call.str()?;
                let mut rgba = 0u32;
                let status = self.with(protocol::THEME, |table: &ThemeApiV1| unsafe {
                    (table.color)(table.context, PcStr::from_borrowed(token), &mut rgba)
                });
                reply.i32(status).u64(u64::from(rgba));
            }
            host::THEME_SET_LAYER => {
                let layer = call.str()?;
                reply.i32(self.with(protocol::THEME, |table: &ThemeApiV1| unsafe {
                    (table.set_layer)(table.context, PcStr::from_borrowed(layer))
                }));
            }
            host::REQUESTS_SET_FLAGS => {
                let flags = call.u32()?;
                reply.i32(self.with(protocol::REQUESTS, |table: &RequestsApiV1| unsafe {
                    (table.set_flags)(table.context, flags)
                }));
            }
            host::CLIENT_SET => {
                let (tweak, value) = (call.str()?, call.str()?);
                reply.i32(self.with(protocol::CLIENT, |table: &ClientApiV1| unsafe {
                    (table.set)(table.context, PcStr::from_borrowed(tweak), PcStr::from_borrowed(value))
                }));
            }
            host::CLIENT_CLEAR => {
                let tweak = call.str()?;
                reply.i32(self.with(protocol::CLIENT, |table: &ClientApiV1| unsafe {
                    (table.clear)(table.context, PcStr::from_borrowed(tweak))
                }));
            }
            host::EVENTS_SUBSCRIBE => {
                let (kinds, handler, user) = (call.u64()?, call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::EVENTS, |table: &EventsApiV1| unsafe {
                    if handler == 0 {
                        (table.subscribe)(table.context, kinds, None, null_mut())
                    } else {
                        (table.subscribe)(table.context, kinds, Some(remote_event), self.remember([handler, 0], user))
                    }
                }));
            }
            host::EVENTS_NOTIFY => {
                let (title, body, sound, volume) = (call.str()?, call.str()?, call.str()?, call.u32()?);
                reply.i32(self.with(protocol::EVENTS, |table: &EventsApiV1| unsafe {
                    (table.notify)(
                        table.context,
                        PcStr::from_borrowed(title),
                        PcStr::from_borrowed(body),
                        PcStr::from_borrowed(sound),
                        volume,
                    )
                }));
            }
            host::EXPRESSIONS_SET_RULES => {
                let rules = call.str()?;
                reply.i32(self.with(protocol::EXPRESSIONS, |table: &ExpressionsApiV1| unsafe {
                    (table.set_rules)(table.context, PcStr::from_borrowed(rules))
                }));
            }
            host::EVENTS_SET_NOTIFICATION_RULES => {
                let rules = call.str()?;
                reply.i32(self.with(protocol::EVENTS, |table: &EventsApiV1| unsafe {
                    (table.set_notification_rules)(table.context, PcStr::from_borrowed(rules))
                }));
            }
            host::PROFILES_SET_HOOK => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::PROFILES, |table: &ProfilesApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    (table.set_hook)(table.context, set.then_some(remote_profile_hook as ProfileHookFn), user)
                }));
            }
            host::PROFILES_GET => {
                let user = call.u64()?;
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::PROFILES, |table: &ProfilesApiV1| unsafe {
                    (table.get)(table.context, user, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::PRESENCE_SET_HOOK => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::PRESENCE, |table: &PresenceApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    (table.set_hook)(table.context, set.then_some(remote_presence_hook as PresenceHookFn), user)
                }));
            }
            host::PRESENCE_REFRESH => {
                reply.i32(self.with(protocol::PRESENCE, |table: &PresenceApiV1| unsafe { (table.refresh)(table.context) }));
            }
            host::PRESENCE_GET => {
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status =
                    self.with(protocol::PRESENCE, |table: &PresenceApiV1| unsafe { (table.get)(table.context, &sink) });
                reply.i32(status).str(&output.0);
            }
            host::SOUND_PLAY => {
                let (volume, flags, clip) = (call.u32()?, call.u32()?, call.bytes()?);
                reply.i32(self.with(protocol::SOUND, |table: &SoundApiV1| unsafe {
                    (table.play)(table.context, PcBytes::from_borrowed(clip), volume, flags)
                }));
            }
            host::SOUND_STOP => {
                reply.i32(self.with(protocol::SOUND, |table: &SoundApiV1| unsafe { (table.stop)(table.context) }));
            }
            host::SOUND_ADD_KEY_SOUND => {
                let (kind, volume, clip) = (call.u32()?, call.u32()?, call.bytes()?);
                reply.i32(self.with(protocol::SOUND, |table: &SoundApiV1| unsafe {
                    (table.add_key_sound)(table.context, kind, PcBytes::from_borrowed(clip), volume)
                }));
            }
            host::SOUND_CLEAR_KEY_SOUNDS => {
                reply.i32(self.with(protocol::SOUND, |table: &SoundApiV1| unsafe {
                    (table.clear_key_sounds)(table.context)
                }));
            }
            host::CHANNELS_GUILD | host::CHANNELS_MEMBER | host::CHANNELS_GUILDS | host::CHANNELS_CHANNEL => {
                let first = if method == host::CHANNELS_GUILDS { 0 } else { call.u64()? };
                let user = if method == host::CHANNELS_MEMBER { call.u64()? } else { 0 };
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::CHANNELS, |table: &ChannelsApiV1| unsafe {
                    match method {
                        host::CHANNELS_GUILD => (table.guild)(table.context, first, &sink),
                        host::CHANNELS_MEMBER => (table.member)(table.context, first, user, &sink),
                        host::CHANNELS_GUILDS => (table.guilds)(table.context, &sink),
                        _ => (table.channel)(table.context, first, &sink),
                    }
                });
                reply.i32(status).str(&output.0);
            }
            host::EVENTS_LOOKUP => {
                let (kind, id) = (call.u32()?, call.u64()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::EVENTS, |table: &EventsApiV1| unsafe {
                    (table.lookup)(table.context, kind, id, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::EVENTS_LIST => {
                let kind = call.u32()?;
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::EVENTS, |table: &EventsApiV1| unsafe {
                    (table.list)(table.context, kind, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::EXPRESSIONS_REACT => {
                let (channel, message, emoji, flags) = (call.u64()?, call.u64()?, call.str()?, call.u32()?);
                reply.i32(self.with(protocol::EXPRESSIONS, |table: &ExpressionsApiV1| unsafe {
                    (table.react)(table.context, channel, message, PcStr::from_borrowed(emoji), flags)
                }));
            }
            host::EXPRESSIONS_FAVORITES => {
                let kind = call.u32()?;
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::EXPRESSIONS, |table: &ExpressionsApiV1| unsafe {
                    if (table.struct_size as usize) < size_of::<ExpressionsApiV1>() {
                        return UNSUPPORTED;
                    }
                    (table.favorites)(table.context, kind, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::EXPRESSIONS_SERVER => {
                let guild = call.u64()?;
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::EXPRESSIONS, |table: &ExpressionsApiV1| unsafe {
                    if (table.struct_size as usize) < size_of::<ExpressionsApiV1>() {
                        return UNSUPPORTED;
                    }
                    (table.server)(table.context, guild, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::SEND_SET_HOOK => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::SEND, |table: &SendApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    (table.set_hook)(table.context, set.then_some(remote_send_hook as SendHookFn), user)
                }));
            }
            host::SEND_INSERT_TEXT => {
                let (channel, text) = (call.u64()?, call.str()?);
                reply.i32(self.with(protocol::SEND, |table: &SendApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(SendApiV1, set_ahead) {
                        return UNSUPPORTED;
                    }
                    (table.insert_text)(table.context, channel, PcStr::from_borrowed(text))
                }));
            }
            host::SEND_SET_AHEAD => {
                let ahead = call.u8()?;
                reply.i32(self.with(protocol::SEND, |table: &SendApiV1| unsafe {
                    if (table.struct_size as usize) < size_of::<SendApiV1>() {
                        return UNSUPPORTED;
                    }
                    (table.set_ahead)(table.context, ahead)
                }));
            }
            host::RENDER_SET_RENDERER => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::RENDER, |table: &RenderApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    (table.set_renderer)(table.context, set.then_some(remote_render as RenderFn), user)
                }));
            }
            host::RENDER_REFRESH => {
                reply.i32(self.with(protocol::RENDER, |table: &RenderApiV1| unsafe { (table.refresh)(table.context) }));
            }
            host::ACTIONS_POST => {
                let (channel, text, reply_to, flags) = (call.u64()?, call.str()?, call.u64()?, call.u32()?);
                let mut message = 0u64;
                let status = self.with(protocol::ACTIONS, |table: &ActionsApiV1| unsafe {
                    (table.post)(table.context, channel, PcStr::from_borrowed(text), reply_to, flags, &mut message)
                });
                reply.i32(status).u64(message);
            }
            host::ACTIONS_PIN => {
                let (channel, message, action) = (call.u64()?, call.u64()?, call.u32()?);
                let mut pinned = 0u8;
                let status = self.with(protocol::ACTIONS, |table: &ActionsApiV1| unsafe {
                    (table.pin)(table.context, channel, message, action, &mut pinned)
                });
                reply.i32(status).u64(u64::from(pinned));
            }
            host::ACTIONS_MEMBERS => {
                let channel = call.u64()?;
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::ACTIONS, |table: &ActionsApiV1| unsafe {
                    (table.members)(table.context, channel, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::ACTIONS_FRIEND_INVITES => {
                let (action, code) = (call.u32()?, call.str()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::ACTIONS, |table: &ActionsApiV1| unsafe {
                    (table.friend_invites)(table.context, action, PcStr::from_borrowed(code), &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::ACTIONS_NOW_PLAYING => {
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::ACTIONS, |table: &ActionsApiV1| unsafe {
                    (table.now_playing)(table.context, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::ACTIONS_REQUEST => {
                let (verb, path, body) = (call.str()?, call.str()?, call.str()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let mut answered = 0u32;
                let status = self.with(protocol::ACTIONS, |table: &ActionsApiV1| unsafe {
                    (table.request)(
                        table.context,
                        PcStr::from_borrowed(verb),
                        PcStr::from_borrowed(path),
                        PcStr::from_borrowed(body),
                        &mut answered,
                        &sink,
                    )
                });
                reply.i32(status).u32(answered).str(&output.0);
            }
            host::AUDIO_SET_SOUND => {
                let (name, contents) = (call.str()?, call.bytes()?);
                reply.i32(self.with(protocol::AUDIO, |table: &AudioApiV1| unsafe {
                    (table.set_sound)(table.context, PcStr::from_borrowed(name), PcBytes::from_borrowed(contents))
                }));
            }
            host::AUDIO_USE_SOUND => {
                let (name, other) = (call.str()?, call.str()?);
                reply.i32(self.with(protocol::AUDIO, |table: &AudioApiV1| unsafe {
                    if (table.struct_size as usize) < size_of::<AudioApiV1>() {
                        return UNSUPPORTED;
                    }
                    (table.use_sound)(table.context, PcStr::from_borrowed(name), PcStr::from_borrowed(other))
                }));
            }
            host::UPLOADS_SET_HOOK => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::UPLOADS, |table: &UploadsApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    (table.set_hook)(table.context, set.then_some(remote_upload_hook as UploadHookFn), user)
                }));
            }
            host::AUDIO_CHOOSE_FILE => {
                let mut name = Gathered(String::new());
                let mut contents = Gathered(Vec::new());
                let (name_sink, contents_sink) = (name.sink(), contents.sink());
                let status = self.with(protocol::AUDIO, |table: &AudioApiV1| unsafe {
                    (table.choose_file)(table.context, &name_sink, &contents_sink)
                });
                reply.i32(status).str(&name.0).bytes(&contents.0);
            }
            host::ACCOUNT_SESSIONS => {
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::ACCOUNT, |table: &AccountApiV1| unsafe {
                    (table.sessions)(table.context, &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::COMMANDS_SET => {
                let (callback, user) = (call.u64()?, call.u64()?);
                let count = call.count(12)?;
                if count > MAX_COMMANDS {
                    return Err(Malformed);
                }
                let mut texts = Vec::with_capacity(count);
                for _ in 0..count {
                    let (name, description) = (call.str()?, call.str()?);
                    let options = call.count(10)?;
                    if options > MAX_COMMAND_OPTIONS {
                        return Err(Malformed);
                    }
                    let mut kept = Vec::with_capacity(options);
                    for _ in 0..options {
                        kept.push((call.u8()?, call.u8()?, call.str()?, call.str()?));
                    }
                    texts.push((name, description, kept));
                }
                let options: Vec<Vec<CommandOptionV1>> = texts
                    .iter()
                    .map(|(_, _, options)| {
                        options
                            .iter()
                            .map(|&(kind, required, name, description)| CommandOptionV1 {
                                struct_size: size_of::<CommandOptionV1>() as u32,
                                kind,
                                required,
                                reserved: [0; 2],
                                name: PcStr::from_borrowed(name),
                                description: PcStr::from_borrowed(description),
                            })
                            .collect()
                    })
                    .collect();
                let commands: Vec<CommandV1> = texts
                    .iter()
                    .zip(&options)
                    .map(|((name, description, _), options)| CommandV1 {
                        struct_size: size_of::<CommandV1>() as u32,
                        reserved: 0,
                        name: PcStr::from_borrowed(name),
                        description: PcStr::from_borrowed(description),
                        options: options.as_ptr(),
                        option_count: options.len(),
                    })
                    .collect();
                reply.i32(self.with(protocol::COMMANDS, |table: &CommandsApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    (table.set)(
                        table.context,
                        commands.as_ptr(),
                        commands.len(),
                        set.then_some(remote_command as CommandFn),
                        user,
                    )
                }));
            }
            host::HEADER_SET_DECORATOR => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::HEADER, |table: &HeaderApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    // A decorator is called as a renderer is: one signature.
                    (table.set_decorator)(table.context, set.then_some(remote_render as HeaderFn), user)
                }));
            }
            host::LISTS_SET_CHANNEL_NAMER => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::LISTS, |table: &ListsApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    // A namer is called as a renderer is: one signature.
                    (table.set_channel_namer)(table.context, set.then_some(remote_render as ChannelNameFn), user)
                }));
            }
            host::OVERLAY_SHOW | host::OVERLAY_DRAW => {
                let (surface, second) = (call.str()?, call.str()?);
                reply.i32(self.with(protocol::OVERLAY, |table: &OverlayApiV1| unsafe {
                    let call = if method == host::OVERLAY_SHOW { table.show } else { table.draw };
                    call(table.context, PcStr::from_borrowed(surface), PcStr::from_borrowed(second))
                }));
            }
            host::OVERLAY_HIDE => {
                let surface = call.str()?;
                reply.i32(self.with(protocol::OVERLAY, |table: &OverlayApiV1| unsafe {
                    (table.hide)(table.context, PcStr::from_borrowed(surface))
                }));
            }
            host::OVERLAY_ADD_IMAGE => {
                let (width, height, image) = (call.u32()?, call.u32()?, call.bytes()?);
                let mut id = 0u32;
                reply.i32(self.with(protocol::OVERLAY, |table: &OverlayApiV1| unsafe {
                    (table.add_image)(table.context, PcBytes::from_borrowed(image), width, height, &mut id)
                }));
                reply.u32(id);
            }
            host::OVERLAY_REMOVE_IMAGE => {
                let id = call.u32()?;
                reply.i32(self.with(protocol::OVERLAY, |table: &OverlayApiV1| unsafe {
                    (table.remove_image)(table.context, id)
                }));
            }
            host::OVERLAY_SET_HANDLER => {
                let (handler, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::OVERLAY, |table: &OverlayApiV1| unsafe {
                    if handler == 0 {
                        (table.set_handler)(table.context, None, null_mut())
                    } else {
                        // An event is delivered as a menu click is: one
                        // signature.
                        (table.set_handler)(table.context, Some(remote_menu_click as OverlayEventFn), self.remember([handler, 0], user))
                    }
                }));
            }
            host::OVERLAY_WINDOW => {
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status =
                    self.with(protocol::OVERLAY, |table: &OverlayApiV1| unsafe { (table.window)(table.context, &sink) });
                reply.i32(status).str(&output.0);
            }
            host::SHORTCUTS_SET => {
                let json = call.str()?;
                reply.i32(self.with(protocol::SHORTCUTS, |table: &ShortcutsApiV1| unsafe {
                    (table.set)(table.context, PcStr::from_borrowed(json))
                }));
            }
            host::SHORTCUTS_SET_HANDLER => {
                let (handler, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::SHORTCUTS, |table: &ShortcutsApiV1| unsafe {
                    if handler == 0 {
                        (table.set_handler)(table.context, None, null_mut())
                    } else {
                        // A press is delivered as a menu click is.
                        (table.set_handler)(table.context, Some(remote_menu_click as ShortcutFn), self.remember([handler, 0], user))
                    }
                }));
            }
            host::DESKTOP_START => {
                let (program, arguments, input, environment) = (call.str()?, call.str()?, call.bytes()?, call.str()?);
                let request = RunRequestV1 {
                    struct_size: size_of::<RunRequestV1>() as u32,
                    timeout_ms: 0,
                    program: PcStr::from_borrowed(program),
                    arguments: PcStr::from_borrowed(arguments),
                    input: PcBytes::from_borrowed(input),
                    max_output: 0,
                    environment: PcStr::from_borrowed(environment),
                    output_file: PcStr::from_borrowed(""),
                };
                let mut handle = 0u64;
                // A host from before `start` has a shorter table.
                let status = self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(DesktopApiV1, end) + 8 {
                        return UNSUPPORTED;
                    }
                    (table.start)(table.context, &request, &mut handle)
                });
                reply.i32(status).u64(handle);
            }
            host::DESKTOP_WRITE => {
                let (handle, data) = (call.u64()?, call.bytes()?);
                reply.i32(self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(DesktopApiV1, end) + 8 {
                        return UNSUPPORTED;
                    }
                    (table.write)(table.context, handle, PcBytes::from_borrowed(data))
                }));
            }
            host::DESKTOP_READ => {
                let (handle, timeout_ms) = (call.u64()?, call.u32()?);
                let mut output = Gathered(Vec::new());
                let sink = output.sink();
                let status = self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(DesktopApiV1, end) + 8 {
                        return UNSUPPORTED;
                    }
                    (table.read)(table.context, handle, timeout_ms, &sink)
                });
                reply.i32(status).bytes(&output.0);
            }
            host::DESKTOP_END => {
                let handle = call.u64()?;
                reply.i32(self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(DesktopApiV1, end) + 8 {
                        return UNSUPPORTED;
                    }
                    (table.end)(table.context, handle)
                }));
            }
            host::DESKTOP_ASK_PERMISSION => {
                let (entries, reason) = (call.str()?, call.str()?);
                reply.i32(self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(DesktopApiV1, give_back) + 8 {
                        return UNSUPPORTED;
                    }
                    (table.ask_permission)(table.context, PcStr::from_borrowed(entries), PcStr::from_borrowed(reason))
                }));
            }
            host::DESKTOP_GIVE_BACK => {
                let entries = call.str()?;
                reply.i32(self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(DesktopApiV1, give_back) + 8 {
                        return UNSUPPORTED;
                    }
                    (table.give_back)(table.context, PcStr::from_borrowed(entries))
                }));
            }
            host::COMPOSER_SET_HANDLER => {
                let (handler, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::COMPOSER, |table: &ComposerApiV1| unsafe {
                    if handler == 0 {
                        (table.set_handler)(table.context, None, null_mut())
                    } else {
                        // An event is delivered as a menu click is.
                        (table.set_handler)(table.context, Some(remote_menu_click as ComposerEventFn), self.remember([handler, 0], user))
                    }
                }));
            }
            host::COMPOSER_SET_KEYS | host::COMPOSER_EDIT => {
                let json = call.str()?;
                reply.i32(self.with(protocol::COMPOSER, |table: &ComposerApiV1| unsafe {
                    let call = if method == host::COMPOSER_SET_KEYS { table.set_keys } else { table.edit };
                    call(table.context, PcStr::from_borrowed(json))
                }));
            }
            host::COMPOSER_READ => {
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::COMPOSER, |table: &ComposerApiV1| unsafe { (table.read)(table.context, &sink) });
                reply.i32(status).str(&output.0);
            }
            host::LISTS_REFRESH => {
                reply.i32(self.with(protocol::LISTS, |table: &ListsApiV1| unsafe { (table.refresh)(table.context) }));
            }
            host::HEADER_REFRESH => {
                reply.i32(self.with(protocol::HEADER, |table: &HeaderApiV1| unsafe { (table.refresh)(table.context) }));
            }
            host::MEMBER_LIST_SET_DECORATOR => {
                let (callback, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::MEMBER_LIST, |table: &MemberListApiV1| unsafe {
                    let set = callback != 0;
                    let user = if set { self.remember([callback, 0], user) } else { null_mut() };
                    // A decorator is called as a renderer is: one signature.
                    (table.set_decorator)(table.context, set.then_some(remote_render as MemberListFn), user)
                }));
            }
            host::MEMBER_LIST_REFRESH => {
                reply.i32(self.with(protocol::MEMBER_LIST, |table: &MemberListApiV1| unsafe { (table.refresh)(table.context) }));
            }
            host::NAVIGATION_CURRENT => {
                let mut channel = 0u64;
                reply.i32(self.with(protocol::NAVIGATION, |table: &NavigationApiV1| unsafe {
                    (table.current)(table.context, &mut channel)
                }));
                reply.u64(channel);
            }
            host::NAVIGATION_WATCH => {
                let (handler, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::NAVIGATION, |table: &NavigationApiV1| unsafe {
                    if handler == 0 {
                        (table.watch)(table.context, None, null_mut())
                    } else {
                        (table.watch)(table.context, Some(remote_navigation), self.remember([handler, 0], user))
                    }
                }));
            }
            host::NAVIGATION_SET_START_CHANNEL => {
                let channel = call.u64()?;
                reply.i32(self.with(protocol::NAVIGATION, |table: &NavigationApiV1| unsafe {
                    (table.set_start_channel)(table.context, channel)
                }));
            }

            host::CHAT_EDIT_MESSAGE => {
                let (channel, message, edit) = (call.u64()?, call.u64()?, call.str()?);
                reply.i32(self.with(protocol::CHAT, |table: &ChatApiV1| unsafe {
                    (table.edit_message)(table.context, channel, message, PcStr::from_borrowed(edit))
                }));
            }
            host::CHAT_JUMP => {
                let (channel, message) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::CHAT, |table: &ChatApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(ChatApiV1, history) {
                        return UNSUPPORTED;
                    }
                    (table.jump)(table.context, channel, message)
                }));
            }
            host::CHAT_HISTORY | host::CHAT_SEARCH => {
                let (channel, query) = (call.u64()?, call.str()?);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::CHAT, |table: &ChatApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(ChatApiV1, show_local) {
                        return UNSUPPORTED;
                    }
                    let call = if method == host::CHAT_HISTORY { table.history } else { table.search };
                    call(table.context, channel, PcStr::from_borrowed(query), &sink)
                });
                reply.i32(status).str(&output.0);
            }
            host::CHAT_SHOW_LOCAL => {
                let (channel, local) = (call.u64()?, call.str()?);
                let mut message = 0u64;
                let status = self.with(protocol::CHAT, |table: &ChatApiV1| unsafe {
                    if (table.struct_size as usize) < size_of::<ChatApiV1>() {
                        return UNSUPPORTED;
                    }
                    (table.show_local)(table.context, channel, PcStr::from_borrowed(local), &mut message)
                });
                reply.i32(status).u64(message);
            }
            host::CHAT_UPDATE_LOCAL => {
                let (channel, message, local) = (call.u64()?, call.u64()?, call.str()?);
                reply.i32(self.with(protocol::CHAT, |table: &ChatApiV1| unsafe {
                    if (table.struct_size as usize) < size_of::<ChatApiV1>() {
                        return UNSUPPORTED;
                    }
                    (table.update_local)(table.context, channel, message, PcStr::from_borrowed(local))
                }));
            }
            host::CHAT_HIDE_LOCAL => {
                let (channel, message) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::CHAT, |table: &ChatApiV1| unsafe {
                    if (table.struct_size as usize) < size_of::<ChatApiV1>() {
                        return UNSUPPORTED;
                    }
                    (table.hide_local)(table.context, channel, message)
                }));
            }
            host::BLOCKED_MESSAGES_CONFIGURE => {
                let flags = call.u32()?;
                let count = call.count(8)?;
                let mut users = Vec::with_capacity(count);
                for _ in 0..count {
                    users.push(call.u64()?);
                }
                reply.i32(self.with(protocol::BLOCKED_MESSAGES, |table: &BlockedMessagesApiV1| unsafe {
                    (table.configure)(table.context, flags, users.as_ptr(), users.len())
                }));
            }
            host::NET_REQUEST => {
                let (timeout_ms, max_response) = (call.u32()?, call.u64()?);
                let (verb, url, headers, body) = (call.str()?, call.str()?, call.str()?, call.bytes()?);
                let request = NetRequestV1 {
                    struct_size: size_of::<NetRequestV1>() as u32,
                    timeout_ms,
                    method: PcStr::from_borrowed(verb),
                    url: PcStr::from_borrowed(url),
                    headers: PcStr::from_borrowed(headers),
                    body: PcBytes::from_borrowed(body),
                    max_response,
                };
                let mut output = Gathered(Vec::new());
                let sink = output.sink();
                let mut answered = 0u32;
                let status = self.with(protocol::NET, |table: &NetApiV1| unsafe {
                    (table.request)(table.context, &request, &mut answered, &sink)
                });
                reply.i32(status).u32(answered).bytes(&output.0);
            }
            host::DESKTOP_CLIPBOARD_TEXT => {
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    (table.clipboard_text)(table.context, &sink)
                });
                reply.i32(status).str(&output.0);
                erase(output.0.into_bytes());
            }
            host::DESKTOP_SET_CLIPBOARD_TEXT => {
                let text = call.str()?;
                reply.i32(self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    (table.set_clipboard_text)(table.context, PcStr::from_borrowed(text))
                }));
            }
            host::DESKTOP_OPEN_LINK => {
                let url = call.str()?;
                reply.i32(self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    (table.open_link)(table.context, PcStr::from_borrowed(url))
                }));
            }
            host::DESKTOP_RUN => {
                let (timeout_ms, max_output) = (call.u32()?, call.u64()?);
                let (program, arguments, input, environment) = (call.str()?, call.str()?, call.bytes()?, call.str()?);
                let output_file = call.str()?;
                let request = RunRequestV1 {
                    struct_size: size_of::<RunRequestV1>() as u32,
                    timeout_ms,
                    program: PcStr::from_borrowed(program),
                    arguments: PcStr::from_borrowed(arguments),
                    input: PcBytes::from_borrowed(input),
                    max_output,
                    environment: PcStr::from_borrowed(environment),
                    output_file: PcStr::from_borrowed(output_file),
                };
                let (mut output, mut errors) = (Gathered(Vec::new()), Gathered(Vec::new()));
                let (output_sink, errors_sink) = (output.sink(), errors.sink());
                let mut code = 0i32;
                // A host from before `run` has a shorter table: it cannot run
                // anything.
                let status = self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    if (table.struct_size as usize) < std::mem::offset_of!(DesktopApiV1, run) + 8 {
                        return UNSUPPORTED;
                    }
                    (table.run)(table.context, &request, &mut code, &output_sink, &errors_sink)
                });
                reply.i32(status).i32(code).bytes(&output.0).bytes(&errors.0);
            }
            host::MENUS_SET_ITEMS => {
                // Three numbers and two lengths at the least.
                let count = call.count(20)?;
                let mut parsed = Vec::with_capacity(count);
                for _ in 0..count {
                    parsed.push((call.u32()?, call.u32()?, call.u32()?, call.str()?, call.str()?));
                }
                let items: Vec<MenuItemV1> = parsed
                    .iter()
                    .map(|&(menu, flags, icon, id, label)| MenuItemV1 {
                        struct_size: size_of::<MenuItemV1>() as u32,
                        menu,
                        flags,
                        icon,
                        id: PcStr::from_borrowed(id),
                        label: PcStr::from_borrowed(label),
                    })
                    .collect();
                reply.i32(self.with(protocol::MENUS, |table: &MenusApiV1| unsafe {
                    (table.set_items)(table.context, items.as_ptr(), items.len())
                }));
            }
            host::MENUS_SET_HANDLER => {
                let (handler, user) = (call.u64()?, call.u64()?);
                reply.i32(self.with(protocol::MENUS, |table: &MenusApiV1| unsafe {
                    if handler == 0 {
                        (table.set_handler)(table.context, None, null_mut())
                    } else {
                        (table.set_handler)(table.context, Some(remote_menu_click), self.remember([handler, 0], user))
                    }
                }));
            }
            host::DESKTOP_EDIT_FILE => {
                let name = call.str()?;
                reply.i32(self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    (table.edit_file)(table.context, PcStr::from_borrowed(name))
                }));
            }
            host::DESKTOP_SHOW => {
                let (flags, title, body, buttons) = (call.u32()?, call.str()?, call.str()?, call.str()?);
                let (image, asks) = (call.bytes()?, call.u8()? != 0);
                let dialog = DesktopDialogV1 {
                    struct_size: size_of::<DesktopDialogV1>() as u32,
                    flags,
                    title: PcStr::from_borrowed(title),
                    body: PcStr::from_borrowed(body),
                    buttons: PcStr::from_borrowed(buttons),
                    image: PcBytes::from_borrowed(image),
                    active: asks.then_some(remote_active as DesktopActiveFn),
                    user: std::ptr::from_ref(self).cast_mut().cast(),
                };
                let mut outcome = 0u32;
                let status = self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    (table.show)(table.context, &dialog, &mut outcome)
                });
                reply.i32(status).u64(u64::from(outcome));
            }
            host::DESKTOP_ASK => {
                let (title, accept, asks) = (call.str()?, call.str()?, call.u8()? != 0);
                let mut output = Gathered(String::new());
                let sink = output.sink();
                let status = self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    (table.ask)(
                        table.context,
                        PcStr::from_borrowed(title),
                        PcStr::from_borrowed(accept),
                        asks.then_some(remote_active as DesktopActiveFn),
                        std::ptr::from_ref(self).cast_mut().cast(),
                        &sink,
                    )
                });
                reply.i32(status).str(&output.0);
                erase(output.0.into_bytes());
            }
            host::DESKTOP_SAVE_FILE => {
                let (name, contents) = (call.str()?, call.bytes()?);
                reply.i32(self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    (table.save_file)(table.context, PcStr::from_borrowed(name), PcBytes::from_borrowed(contents))
                }));
            }
            host::DESKTOP_READ_FILE => {
                let (path, max) = (call.str()?, call.u64()?);
                let mut output = Gathered(Vec::new());
                let sink = output.sink();
                let status = self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    (table.read_file)(table.context, PcStr::from_borrowed(path), max, &sink)
                });
                reply.i32(status).bytes(&output.0);
                erase(output.0);
            }
            host::DESKTOP_PROTECT | host::DESKTOP_UNPROTECT => {
                let (data, entropy) = (call.bytes()?, call.bytes()?);
                let mut output = Gathered(Vec::new());
                let sink = output.sink();
                let status = self.with(protocol::DESKTOP, |table: &DesktopApiV1| unsafe {
                    let run = if method == host::DESKTOP_PROTECT { table.protect } else { table.unprotect };
                    run(table.context, PcBytes::from_borrowed(data), PcBytes::from_borrowed(entropy), &sink)
                });
                reply.i32(status).bytes(&output.0);
                erase(output.0);
            }
            host::DEVICES_SECURITY_KEY => {
                let (flags, timeout_ms, attachment, user_verification) =
                    (call.u32()?, call.u32()?, call.u32()?, call.u32()?);
                let (relying_party, client_data, credential, salt) =
                    (call.str()?, call.str()?, call.bytes()?, call.bytes()?);
                let request = SecurityKeyRequestV1 {
                    struct_size: size_of::<SecurityKeyRequestV1>() as u32,
                    flags,
                    timeout_ms,
                    attachment,
                    user_verification,
                    reserved: 0,
                    relying_party: PcStr::from_borrowed(relying_party),
                    client_data: PcStr::from_borrowed(client_data),
                    credential: PcBytes::from_borrowed(credential),
                    hmac_salt: PcBytes::from_borrowed(salt),
                };
                let mut parts = [const { Gathered(Vec::new()) }; 4];
                let [authenticator_data, signature, credential, secret] = &mut parts;
                let result = SecurityKeyResultV1 {
                    struct_size: size_of::<SecurityKeyResultV1>() as u32,
                    reserved: 0,
                    authenticator_data: authenticator_data.sink(),
                    signature: signature.sink(),
                    credential: credential.sink(),
                    secret: secret.sink(),
                };
                let status = self.with(protocol::DEVICES, |table: &DevicesApiV1| unsafe {
                    (table.security_key)(table.context, &request, &result)
                });
                reply.i32(status);
                for part in parts {
                    if status == OK {
                        reply.bytes(&part.0);
                    }
                    erase(part.0);
                }
            }
            host::DEVICES_USB_OPEN => {
                let (vendor, product, guid, interface) = (call.u16()?, call.u16()?, call.bytes()?, call.u8()?);
                let device = UsbDeviceV1 {
                    struct_size: size_of::<UsbDeviceV1>() as u32,
                    vendor,
                    product,
                    interface_guid: guid.try_into().map_err(|_| Malformed)?,
                    interface,
                    reserved: [0; 7],
                };
                let (mut handle, mut os_error) = (INVALID_HANDLE, 0u32);
                let status = self.with(protocol::DEVICES, |table: &DevicesApiV1| unsafe {
                    (table.usb_open)(table.context, &device, &mut handle, &mut os_error)
                });
                reply.i32(status).u64(handle).u32(os_error);
            }
            host::DEVICES_USB_DESCRIBE => {
                let handle = call.u64()?;
                let mut interface =
                    UsbInterfaceV1 { struct_size: size_of::<UsbInterfaceV1>() as u32, ..Default::default() };
                let mut os_error = 0u32;
                let status = self.with(protocol::DEVICES, |table: &DevicesApiV1| unsafe {
                    (table.usb_describe)(table.context, handle, &mut interface, &mut os_error)
                });
                let count = (interface.endpoint_count as usize).min(USB_MAX_ENDPOINTS);
                reply.i32(status).u32(os_error);
                reply.u8(interface.class).u8(interface.subclass).u8(interface.protocol).u8(count as u8);
                for endpoint in &interface.endpoints[..count] {
                    reply.u8(endpoint.address).u8(endpoint.kind).u16(endpoint.max_packet);
                }
            }
            host::DEVICES_USB_WRITE => {
                let (handle, endpoint, timeout_ms, data) = (call.u64()?, call.u8()?, call.u32()?, call.bytes()?);
                let (mut sent, mut os_error) = (0u32, 0u32);
                let status = self.with(protocol::DEVICES, |table: &DevicesApiV1| unsafe {
                    (table.usb_write)(
                        table.context,
                        handle,
                        endpoint,
                        timeout_ms,
                        PcBytes::from_borrowed(data),
                        &mut sent,
                        &mut os_error,
                    )
                });
                reply.i32(status).u32(sent).u32(os_error);
            }
            host::DEVICES_USB_READ => {
                let (handle, endpoint, timeout_ms) = (call.u64()?, call.u8()?, call.u32()?);
                let capacity = call.u32()?.min(LARGEST_USB_READ);
                let mut buffer = vec![0u8; capacity as usize];
                let (mut received, mut os_error) = (0u32, 0u32);
                let status = self.with(protocol::DEVICES, |table: &DevicesApiV1| unsafe {
                    (table.usb_read)(
                        table.context,
                        handle,
                        endpoint,
                        timeout_ms,
                        buffer.as_mut_ptr(),
                        capacity,
                        &mut received,
                        &mut os_error,
                    )
                });
                let got = if status == OK { (received as usize).min(buffer.len()) } else { 0 };
                reply.i32(status).u32(os_error).bytes(&buffer[..got]);
                erase(buffer);
            }
            host::DEVICES_USB_RESET => {
                let (handle, endpoint) = (call.u64()?, call.u8()?);
                let mut os_error = 0u32;
                let status = self.with(protocol::DEVICES, |table: &DevicesApiV1| unsafe {
                    (table.usb_reset)(table.context, handle, endpoint, &mut os_error)
                });
                reply.i32(status).u32(os_error);
            }
            host::DEVICES_USB_CLOSE => {
                let handle = call.u64()?;
                reply.i32(self.with(protocol::DEVICES, |table: &DevicesApiV1| unsafe {
                    (table.usb_close)(table.context, handle)
                }));
            }
            _ => return Err(Malformed),
        }
        Ok(())
    }
}

/// Overwrites what may have been a secret before its memory is given back.
fn erase(mut bytes: Vec<u8>) {
    for byte in &mut bytes {
        // SAFETY: every byte of the vector is writable.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

/// Asks the plugin thread that is waiting on a dialog whether it still
/// wants it. A plugin that is gone, or takes too long to say, does not.
unsafe extern "C" fn remote_active(user: *mut c_void) -> u8 {
    contained(0, || {
        // SAFETY: `user` is the sandbox that lent itself for the dialog's
        // call, which is still under way on this thread.
        let sandbox = unsafe { &*user.cast_const().cast::<Arc<Inner>>() };
        sandbox
            .ask(plugin::ACTIVE, Some(UI_LIMIT), |_| {})
            .ok()
            .and_then(|reply| Reader::new(&reply).u8().ok())
            .unwrap_or(0)
    })
}

impl Remote {
    /// Asks the plugin's process to run this callback, if it still can.
    fn ask(&self, method: u16, build: impl FnOnce(&mut Writer)) -> Option<Vec<u8>> {
        let sandbox = self.sandbox.upgrade()?;
        sandbox.ask(method, sandbox.patience(), build).ok()
    }
}

/// # Safety
/// `user` must be a `Remote` the host was given by this module.
unsafe fn remote<'a>(user: *mut c_void) -> Option<&'a Remote> {
    // SAFETY: guaranteed by the caller.
    unsafe { user.cast::<Remote>().as_ref() }
}

unsafe extern "C" fn remote_task(user: *mut c_void, op: PcOp) -> Status {
    contained(PLUGIN_PANICKED, || {
        // SAFETY: the host passes back what `TASKS_SPAWN` registered.
        let Some(remote) = (unsafe { remote(user) }) else {
            return INVALID_ARGUMENT;
        };
        remote
            .ask(plugin::TASK, |request| {
                request.u64(remote.functions[0]).u64(remote.user).u64(op);
            })
            .and_then(|reply| Reader::new(&reply).i32().ok())
            // A plugin that is gone has no more ticks to run.
            .unwrap_or(CANCELLED)
    })
}

unsafe extern "C" fn remote_drop(user: *mut c_void) {
    contained((), || {
        if user.is_null() {
            return;
        }
        // SAFETY: the host calls this once, after the task's last run.
        let remote = unsafe { Box::from_raw(user.cast::<Remote>()) };
        if let Some(sandbox) = remote.sandbox.upgrade() {
            sandbox.tasks.fetch_sub(1, Ordering::AcqRel);
        }
        if remote.drop_user != 0 {
            let _ = remote.ask(plugin::DROP, |request| {
                request.u64(remote.drop_user).u64(remote.user);
            });
        }
    });
}

unsafe extern "C" fn remote_ui_event(user: *mut c_void, id: PcStr, channel: u64, value: u8) {
    contained((), || {
        // SAFETY: the host passes back what was registered, and lends the ID.
        let (Some(remote), Ok(id)) = (unsafe { (remote(user), id.as_str()) }) else {
            return;
        };
        let _ = remote.ask(plugin::UI_EVENT, |request| {
            request.u64(remote.functions[0]).u64(remote.user).str(id).u64(channel).u8(value);
        });
    });
}

unsafe extern "C" fn remote_menu_click(user: *mut c_void, menu: u32, item: PcStr, target: PcStr) {
    contained((), || {
        // SAFETY: the host passes back what was registered, and lends the
        // text for this call.
        let (Some(remote), Ok(item), Ok(target)) = (unsafe { (remote(user), item.as_str(), target.as_str()) }) else {
            return;
        };
        let _ = remote.ask(plugin::MENU_CLICK, |request| {
            request.u64(remote.functions[0]).u64(remote.user).u32(menu).str(item).str(target);
        });
    });
}

/// A channel the user opened, delivered on the host thread that serves this
/// plugin's watch.
unsafe extern "C" fn remote_navigation(user: *mut c_void, channel: u64) -> Status {
    contained(PLUGIN_PANICKED, || {
        // SAFETY: the host passes back what was registered.
        let Some(remote) = (unsafe { remote(user) }) else {
            return INVALID_ARGUMENT;
        };
        remote
            .ask(plugin::NAVIGATION_OPENED, |request| {
                request.u64(remote.functions[0]).u64(remote.user).u64(channel);
            })
            .and_then(|reply| Reader::new(&reply).i32().ok())
            .unwrap_or(INVALID_STATE)
    })
}

/// A gateway event, delivered on the host thread that serves this
/// plugin's subscription.
unsafe extern "C" fn remote_event(user: *mut c_void, event: *const EventV1) -> Status {
    contained(PLUGIN_PANICKED, || {
        // SAFETY: the host passes back what was registered, and lends the
        // event and its texts for this call.
        let (Some(remote), Some(event)) = (unsafe { (remote(user), event.as_ref()) }) else {
            return INVALID_ARGUMENT;
        };
        // SAFETY: as above.
        let text = |value: PcStr| unsafe { value.as_str() }.unwrap_or_default();
        remote
            .ask(plugin::EVENT, |request| {
                request.u64(remote.functions[0]).u64(remote.user);
                request.u32(event.kind).u64(event.account).u64(event.channel).u64(event.guild);
                request.u64(event.user).u64(event.message).u32(event.flags);
                request.str(text(event.text)).str(text(event.previous)).str(text(event.json));
            })
            .and_then(|reply| Reader::new(&reply).i32().ok())
            .unwrap_or(INVALID_STATE)
    })
}

/// Reads what a callback wrote, write by write.
fn parts<'a>(reply: &mut Reader<'a>) -> Result<Vec<&'a [u8]>, Malformed> {
    let count = reply.count(4)?;
    (0..count).map(|_| reply.bytes()).collect()
}

/// Passes on the answer of a callback that writes text: whether it
/// answered, and what it wrote. Text that is not UTF-8 is no answer.
///
/// # Safety
/// `sink` must be null or live.
unsafe fn pass_text(reply: Option<Vec<u8>>, sink: *const TextSinkV1) -> u8 {
    // SAFETY: guaranteed by the caller.
    u8::from(unsafe { pass_answer(reply, sink) } != 0)
}

/// As `pass_text`, but gives back the plugin's answer as it was.
///
/// # Safety
/// As for `pass_text`.
unsafe fn pass_answer(reply: Option<Vec<u8>>, sink: *const TextSinkV1) -> u8 {
    let Some(reply) = reply else { return 0 };
    // SAFETY: guaranteed by the caller.
    unsafe { answer_from(&reply, sink) }
}

/// As `pass_answer`, from a reply the caller keeps.
///
/// # Safety
/// As for `pass_text`.
unsafe fn answer_from(reply: &[u8], sink: *const TextSinkV1) -> u8 {
    let mut reply = Reader::new(reply);
    let (Ok(done), Ok(written)) = (reply.u8(), parts(&mut reply)) else {
        return 0;
    };
    let Ok(written) = written.into_iter().map(std::str::from_utf8).collect::<Result<Vec<_>, _>>() else {
        return 0;
    };
    if done == 0 || sink.is_null() {
        return 0;
    }
    for part in written {
        // SAFETY: guaranteed by the caller.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(part)) };
    }
    done
}

unsafe extern "C" fn remote_encrypt(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: the host passes back what was registered, and lends the
        // message and the sink for this call.
        unsafe {
            let (Some(remote), Ok(message)) = (remote(user), message.as_str()) else {
                return 0;
            };
            let reply = remote.ask(plugin::ENCRYPT, |request| {
                request.u64(remote.functions[0]).u64(remote.user).u64(account).u64(channel).str(message);
            });
            pass_text(reply, sink)
        }
    })
}

unsafe extern "C" fn remote_decrypt(user: *mut c_void, hint: u64, message: PcStr, sink: *const TextSinkV1) -> u8 {
    contained(0, || {
        // SAFETY: as in `remote_encrypt`.
        unsafe {
            let (Some(remote), Ok(message)) = (remote(user), message.as_str()) else {
                return 0;
            };
            let reply = remote.ask(plugin::DECRYPT, |request| {
                request.u64(remote.functions[0]).u64(remote.user).u64(hint).str(message);
            });
            pass_text(reply, sink)
        }
    })
}

/// # Safety
/// As [`remote_encrypt`].
unsafe fn rewrite(
    which: usize,
    user: *mut c_void,
    numbers: [u64; 3],
    message: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: guaranteed by the caller.
        unsafe {
            let (Some(remote), Ok(message)) = (remote(user), message.as_str()) else {
                return 0;
            };
            let reply = remote.ask(plugin::REWRITE, |request| {
                request.u64(remote.functions[which]).u64(remote.user);
                request.u64(numbers[0]).u64(numbers[1]).u64(numbers[2]).str(message);
            });
            pass_text(reply, sink)
        }
    })
}

/// A projector, the hook that seals an edit, or the one that finishes a
/// message whose files were prepared: a registration's first function.
unsafe extern "C" fn remote_rewrite(
    user: *mut c_void,
    first: u64,
    second: u64,
    third: u64,
    message: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    // SAFETY: as in `remote_encrypt`.
    unsafe { rewrite(0, user, [first, second, third], message, sink) }
}

/// A notification may wait only as long as a UI callback. On failure
/// there is no preview.
unsafe extern "C" fn remote_notification_preview(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: u64,
    author: u64,
    envelope: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: as in `remote_encrypt`.
        unsafe {
            let (Some(remote), Ok(envelope)) = (remote(user), envelope.as_str()) else {
                return 0;
            };
            let Some(sandbox) = remote.sandbox.upgrade() else {
                return 0;
            };
            let Ok(reply) = sandbox.ask(plugin::NOTIFICATION_PREVIEW, Some(UI_LIMIT), |request| {
                request.u64(remote.functions[0]).u64(remote.user);
                request.u64(account).u64(channel).u64(message).u64(author).str(envelope);
            }) else {
                return 0;
            };
            let done = u8::from(answer_from(&reply, sink) != 0);
            // What the plugin wrote is a decrypted message.
            erase(reply);
            done
        }
    })
}

/// A send hook. Phoenix waits on it to send, so a plugin that keeps it
/// waiting longer than it may keep the UI thread is ended, and the message
/// leaves as it was.
unsafe extern "C" fn remote_send_hook(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: u64,
    body: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: as in `remote_encrypt`.
        unsafe {
            let (Some(remote), Ok(body)) = (remote(user), body.as_str()) else {
                return 0;
            };
            let Some(sandbox) = remote.sandbox.upgrade() else { return 0 };
            let reply = sandbox
                .ask(plugin::REWRITE, Some(UI_LIMIT), |request| {
                    request.u64(remote.functions[0]).u64(remote.user);
                    request.u64(account).u64(channel).u64(message).str(body);
                })
                .ok();
            pass_text(reply, sink)
        }
    })
}

/// A renderer. The host asks it from worker threads of its own, about
/// each message drawn, so one that takes longer than a plugin may keep the
/// UI thread waiting is ended, and the message is drawn as it is.
unsafe extern "C" fn remote_render(
    user: *mut c_void,
    channel: u64,
    message: u64,
    guild: u64,
    json: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: as in `remote_encrypt`.
        unsafe {
            let (Some(remote), Ok(json)) = (remote(user), json.as_str()) else {
                return 0;
            };
            let Some(sandbox) = remote.sandbox.upgrade() else { return 0 };
            let reply = sandbox
                .ask(plugin::REWRITE, Some(UI_LIMIT), |request| {
                    request.u64(remote.functions[0]).u64(remote.user);
                    request.u64(channel).u64(message).u64(guild).str(json);
                })
                .ok();
            pass_text(reply, sink)
        }
    })
}

/// A profile hook. Phoenix waits for it before it reads the profile, so
/// one that takes longer than a plugin may keep the UI thread waiting is
/// ended, and the profile is shown as it is.
unsafe extern "C" fn remote_profile_hook(
    user: *mut c_void,
    account: u64,
    profile_user: u64,
    guild: u64,
    json: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: as in `remote_encrypt`.
        unsafe {
            let (Some(remote), Ok(json)) = (remote(user), json.as_str()) else {
                return 0;
            };
            let Some(sandbox) = remote.sandbox.upgrade() else { return 0 };
            let reply = sandbox
                .ask(plugin::REWRITE, Some(UI_LIMIT), |request| {
                    request.u64(remote.functions[0]).u64(remote.user);
                    request.u64(account).u64(profile_user).u64(guild).str(json);
                })
                .ok();
            pass_text(reply, sink)
        }
    })
}

/// A presence hook. Phoenix's gateway waits for it before the presence
/// leaves, so one that takes longer than a plugin may keep the UI thread
/// waiting is ended, and the presence is sent as it is.
unsafe extern "C" fn remote_presence_hook(user: *mut c_void, account: u64, json: PcStr, sink: *const TextSinkV1) -> u8 {
    contained(0, || {
        // SAFETY: as in `remote_encrypt`.
        unsafe {
            let (Some(remote), Ok(json)) = (remote(user), json.as_str()) else {
                return 0;
            };
            let Some(sandbox) = remote.sandbox.upgrade() else { return 0 };
            let reply = sandbox
                .ask(plugin::PRESENCE, Some(UI_LIMIT), |request| {
                    request.u64(remote.functions[0]).u64(remote.user);
                    request.u64(account).str(json);
                })
                .ok();
            pass_text(reply, sink)
        }
    })
}

unsafe extern "C" fn remote_command(
    user: *mut c_void,
    channel: u64,
    name: PcStr,
    options: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: as in `remote_encrypt`.
        unsafe {
            let (Some(remote), Ok(name), Ok(options)) = (remote(user), name.as_str(), options.as_str()) else {
                return 0;
            };
            let Some(sandbox) = remote.sandbox.upgrade() else { return 0 };
            let reply = sandbox
                .ask(plugin::COMMAND, Some(UI_LIMIT), |request| {
                    request.u64(remote.functions[0]).u64(remote.user);
                    request.u64(channel).str(name).str(options);
                })
                .ok();
            pass_answer(reply, sink)
        }
    })
}

/// The hook that opens an edit: an editor registration's second function.
unsafe extern "C" fn remote_open_edit(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message_id: u64,
    message: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    // SAFETY: as in `remote_encrypt`.
    unsafe { rewrite(1, user, [account, channel, message_id], message, sink) }
}

/// An upload hook. A message with files waits for it to send, so one that
/// takes longer than `UPLOAD_LIMIT` is ended, and the file goes as it was.
unsafe extern "C" fn remote_upload_hook(
    user: *mut c_void,
    account: u64,
    channel: u64,
    file: *const PcFileV1,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    contained(UPLOAD_PASS, || {
        // SAFETY: the host passes back what was registered, and lends the
        // file and both sinks for this call.
        unsafe {
            let Some(remote) = remote(user) else { return UPLOAD_PASS };
            if file.is_null() || names.is_null() || blobs.is_null() {
                return UPLOAD_PASS;
            }
            let file = &*file;
            let (Ok(name), Ok(mime), Ok(data)) = (file.name.as_str(), file.mime.as_str(), file.data.as_slice()) else {
                return UPLOAD_PASS;
            };
            let Some(sandbox) = remote.sandbox.upgrade() else { return UPLOAD_PASS };
            let Ok(reply) = sandbox.ask(plugin::UPLOAD, Some(UPLOAD_LIMIT), |request| {
                request.u64(remote.functions[0]).u64(remote.user).u64(account).u64(channel);
                request.str(name).str(mime).bytes(data).u8(file.spoiler);
            }) else {
                return UPLOAD_PASS;
            };
            let mut reply = Reader::new(&reply);
            let (Ok(answer), Ok(named), Ok(written)) = (reply.u8(), parts(&mut reply), parts(&mut reply)) else {
                return UPLOAD_PASS;
            };
            if answer != UPLOAD_REPLACE {
                return UPLOAD_PASS;
            }
            for name in named {
                let Ok(name) = std::str::from_utf8(name) else { return UPLOAD_PASS };
                ((*names).write)((*names).context, PcStr::from_borrowed(name));
            }
            for blob in written {
                ((*blobs).write)((*blobs).context, PcBytes::from_borrowed(blob));
            }
            UPLOAD_REPLACE
        }
    })
}

unsafe extern "C" fn remote_seal_files(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: PcStr,
    files: *const PcFileV1,
    count: usize,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    // SAFETY: as in `remote_encrypt`.
    unsafe { seal_files(0, user, [account, channel], message, (files, count), names, blobs) }
}

/// The preparer of a message's files: a registration's second function.
unsafe extern "C" fn remote_prepare_files(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: PcStr,
    files: *const PcFileV1,
    count: usize,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    // SAFETY: as in `remote_encrypt`.
    unsafe { seal_files(1, user, [account, channel], message, (files, count), names, blobs) }
}

/// # Safety
/// As [`remote_encrypt`], for the message, the files and both sinks.
unsafe fn seal_files(
    which: usize,
    user: *mut c_void,
    [account, channel]: [u64; 2],
    message: PcStr,
    (files, count): (*const PcFileV1, usize),
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: the host passes back what was registered, and lends the
        // message, `count` files and both sinks for this call.
        unsafe {
            let (Some(remote), Ok(message)) = (remote(user), message.as_str()) else {
                return 0;
            };
            if names.is_null() || blobs.is_null() || (files.is_null() && count != 0) {
                return 0;
            }
            let files = if count == 0 { &[] } else { std::slice::from_raw_parts(files, count) };
            let mut lent = Vec::with_capacity(files.len());
            for file in files {
                let (Ok(name), Ok(mime), Ok(data)) = (file.name.as_str(), file.mime.as_str(), file.data.as_slice())
                else {
                    return 0;
                };
                lent.push((name, mime, data, file.spoiler));
            }
            let Some(reply) = remote.ask(plugin::SEAL_FILES, |request| {
                request.u64(remote.functions[which]).u64(remote.user).u64(account).u64(channel).str(message);
                request.u32(lent.len() as u32);
                for (name, mime, data, spoiler) in &lent {
                    request.str(name).str(mime).bytes(data).u8(*spoiler);
                }
            }) else {
                return 0;
            };
            sealed_reply(&reply, names, blobs)
        }
    })
}

/// Writes the plugin's answer to a sealing call, the envelope and names
/// then the encrypted files, to the host's sinks. 1 if the plugin sealed.
///
/// # Safety
/// Both sinks are the host's, lent for the call being answered.
unsafe fn sealed_reply(reply: &[u8], names: *const TextSinkV1, blobs: *const BytesSinkV1) -> u8 {
    let mut reply = Reader::new(reply);
    let (Ok(done), Ok(named), Ok(sealed)) = (reply.u8(), parts(&mut reply), parts(&mut reply)) else {
        return 0;
    };
    let Ok(named) = named.into_iter().map(std::str::from_utf8).collect::<Result<Vec<_>, _>>() else {
        return 0;
    };
    if done == 0 {
        return 0;
    }
    // SAFETY: the caller's.
    unsafe {
        for name in named {
            ((*names).write)((*names).context, PcStr::from_borrowed(name));
        }
        for blob in sealed {
            ((*blobs).write)((*blobs).context, PcBytes::from_borrowed(blob));
        }
    }
    1
}

unsafe extern "C" fn remote_forward(
    user: *mut c_void,
    account: u64,
    destination: u64,
    source: PcStr,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: the host passes back what was registered, and lends the
        // message and both sinks for this call.
        unsafe {
            let (Some(remote), Ok(source)) = (remote(user), source.as_str()) else {
                return 0;
            };
            if names.is_null() || blobs.is_null() {
                return 0;
            }
            let Some(reply) = remote.ask(plugin::FORWARD, |request| {
                request.u64(remote.functions[0]).u64(remote.user).u64(account).u64(destination).str(source);
            }) else {
                return 0;
            };
            sealed_reply(&reply, names, blobs)
        }
    })
}

unsafe extern "C" fn remote_seal_edit(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: u64,
    text: PcStr,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    contained(0, || {
        // SAFETY: as in `remote_forward`.
        unsafe {
            let (Some(remote), Ok(text)) = (remote(user), text.as_str()) else {
                return 0;
            };
            if names.is_null() || blobs.is_null() {
                return 0;
            }
            let Some(reply) = remote.ask(plugin::SEAL_EDIT, |request| {
                request.u64(remote.functions[0]).u64(remote.user).u64(account).u64(channel).u64(message).str(text);
            }) else {
                return 0;
            };
            sealed_reply(&reply, names, blobs)
        }
    })
}

unsafe extern "C" fn remote_translate(user: *mut c_void, op: PcOp, message: PcStr) -> Status {
    contained(PLUGIN_PANICKED, || {
        // SAFETY: the host passes back what was registered, and lends the
        // message for this call.
        let (Some(remote), Ok(message)) = (unsafe { (remote(user), message.as_str()) }) else {
            return INVALID_ARGUMENT;
        };
        remote
            .ask(plugin::TRANSLATE, |request| {
                request.u64(remote.functions[0]).u64(remote.user).u64(op).str(message);
            })
            .and_then(|reply| Reader::new(&reply).i32().ok())
            .unwrap_or(ERROR)
    })
}

/// # Safety
/// `instance` must be a sandbox's own pointer, as `into_raw` returns.
unsafe fn sandbox_of(instance: *mut c_void) -> Option<Arc<Inner>> {
    if instance.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller: the pointer came from
    // `Arc::into_raw` and that reference is still held.
    unsafe {
        Arc::increment_strong_count(instance.cast::<Inner>());
        Some(Arc::from_raw(instance.cast::<Inner>()))
    }
}

fn lifecycle(sandbox: &Arc<Inner>, method: u16) -> Status {
    sandbox
        .ask(method, Some(sandbox.patience), |_| {})
        .ok()
        .and_then(|reply| Reader::new(&reply).i32().ok())
        .unwrap_or(ERROR)
}

/// The descriptor's `init`. The sandbox is the one passed in through
/// `instance`, or else the one this thread just asked to describe itself;
/// it becomes the plugin's instance.
unsafe extern "C" fn sandbox_init(api: *const HostApiV1, instance: *mut *mut c_void) -> Status {
    contained(PLUGIN_PANICKED, || {
        if api.is_null() || instance.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: `instance` was checked. A sandbox it holds was put there
        // by the caller; the one remembered here is kept alive by whoever
        // is loading it.
        let Some(sandbox) = (unsafe {
            if (*instance).is_null() {
                *instance = DESCRIBED.get().cast_mut().cast();
            }
            sandbox_of(*instance)
        }) else {
            return INVALID_ARGUMENT;
        };
        sandbox.api.store(api.cast_mut(), Ordering::Release);
        lifecycle(&sandbox, plugin::INIT)
    })
}

unsafe extern "C" fn sandbox_start(instance: *mut c_void) -> Status {
    contained(PLUGIN_PANICKED, || {
        // SAFETY: the manager passes the instance `sandbox_init` left.
        unsafe { sandbox_of(instance) }.map_or(INVALID_ARGUMENT, |sandbox| lifecycle(&sandbox, plugin::START))
    })
}

/// Lets the plugin stop, then ends its process: nothing it registered is
/// called again, and whatever was still running in it is over.
unsafe extern "C" fn sandbox_stop(instance: *mut c_void) -> Status {
    contained(PLUGIN_PANICKED, || {
        // SAFETY: as in `sandbox_start`.
        let Some(sandbox) = (unsafe { sandbox_of(instance) }) else {
            return INVALID_ARGUMENT;
        };
        if !sandbox.gone.load(Ordering::Acquire) {
            // However its own stop went, the process ends next.
            lifecycle(&sandbox, plugin::STOP);
        }
        if sandbox.close("it was stopped") { OK } else { ERROR }
    })
}

unsafe extern "C" fn sandbox_destroy(instance: *mut c_void) {
    contained((), || {
        // SAFETY: as in `sandbox_start`.
        if let Some(sandbox) = unsafe { sandbox_of(instance) } {
            sandbox.close("it was stopped");
        }
    });
}

impl Sandbox {
    /// Starts the plugin's process and loads its DLL there.
    pub fn start(options: Options<'_>) -> Result<Self, String> {
        static GRANTED_RUNNERS: Mutex<std::collections::BTreeSet<PathBuf>> =
            Mutex::new(std::collections::BTreeSet::new());
        let failed = |what: &str, error: &dyn std::fmt::Display| format!("{what}: {error}");
        let container = Container::named(options.container).map_err(|error| failed("no sandbox for it", &error))?;
        // The program is the same for every plugin and no secret; check its
        // ACL once per runner path per process.
        let runner_granted = GRANTED_RUNNERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(options.runner);
        if !runner_granted {
            Container::every()
                .and_then(|every| every.grant(options.runner, false))
                .map_err(|error| failed(&format!("cannot let it use {}", options.runner.display()), &error))?;
            GRANTED_RUNNERS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(options.runner.to_path_buf());
        }
        for (paths, write) in [(options.readable, false), (options.writable, true)] {
            for path in paths {
                container
                    .grant(path, write)
                    .map_err(|error| failed(&format!("cannot let it use {}", path.display()), &error))?;
            }
        }
        for path in options.private {
            container
                .withhold(path)
                .map_err(|error| failed(&format!("cannot keep it out of {}", path.display()), &error))?;
        }
        let (control, control_far) = Link::new().map_err(|error| failed("no link to it", &error))?;
        let (asked, asked_far) = Link::new().map_err(|error| failed("no link to it", &error))?;
        control_far.inheritable().map_err(|error| failed("no link to it", &error))?;
        asked_far.inheritable().map_err(|error| failed("no link to it", &error))?;
        let arguments = format!(
            "{} {} {} {}",
            link::handle_text(control_far.read),
            link::handle_text(control_far.write),
            link::handle_text(asked_far.read),
            link::handle_text(asked_far.write),
        );
        let process = launch::launch(
            options.runner,
            &arguments,
            &container,
            &[control_far.read, control_far.write, asked_far.read, asked_far.write],
            options.memory,
            options.environment,
        )
        .map_err(|error| failed(&format!("cannot start {}", options.runner.display()), &error))?;
        // The process has its ends; these would keep the pipes open after it.
        drop((control_far, asked_far));
        let budget = Budget::new(LARGEST_HELD);
        let (control, asked) = (control.limited(&budget), asked.limited(&budget));

        let sandbox = Arc::new(Inner {
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            process,
            control: Mutex::new(control),
            gone: AtomicBool::new(false),
            reason: Mutex::new(None),
            api: AtomicPtr::new(null_mut()),
            tables: [const { AtomicPtr::new(null_mut()) }; INTERFACES.len()],
            handlers: Mutex::new(Vec::new()),
            described: OnceLock::new(),
            answering: Mutex::new((0, false)),
            answered: Condvar::new(),
            budget,
            links: AtomicUsize::new(0),
            tasks: AtomicUsize::new(0),
            ui_thread: options.ui_thread,
            patience: options.patience,
            on_exit: options.on_exit,
        });
        // Hands out a link to each of the plugin's threads that asks, and
        // is how the host hears that the process has ended.
        let serving = Arc::clone(&sandbox);
        thread::Builder::new()
            .name("plugin-links".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                asked.serve(serving.owner, &|method, _, reply| {
                    if method != host::CONNECT {
                        return Err(Malformed);
                    }
                    let given = serving.accept().unwrap_or((0, 0));
                    reply.u64(given.0).u64(given.1);
                    Ok(())
                });
                serving.kill(if serving.process.wait(0).is_some() {
                    "it stopped unexpectedly"
                } else {
                    "it sent the host something that is not a plugin API call and was stopped"
                });
                (serving.on_exit)();
            })
            .map_err(|error| failed("no thread for it", &error))?;

        let loaded = sandbox
            .ask(plugin::LOAD, Some(options.patience), |request| {
                request.str(&options.library.to_string_lossy());
            })
            .map_err(|_| "its process ended before it loaded".to_string())?;
        let mut loaded = Reader::new(&loaded);
        match loaded.u8() {
            Ok(1) => Ok(Self(sandbox)),
            _ => {
                let error = loaded.str().unwrap_or("it did not load").to_owned();
                sandbox.kill(&error);
                Err(error)
            }
        }
    }

    /// The plugin's descriptor, as the plugin manager reads one from a DLL.
    /// Its four functions run the plugin's in its process.
    pub fn describe(&self, host_abi: u32) -> Result<*const PluginDescriptorV1, String> {
        DESCRIBED.set(Arc::as_ptr(&self.0));
        if let Some(described) = self.0.described.get() {
            return Ok(&described.descriptor);
        }
        let reply = self
            .0
            .ask(plugin::QUERY, Some(self.0.patience), |request| {
                request.u32(host_abi);
            })
            .map_err(|_| self.exit_reason().unwrap_or_else(|| "its process ended".into()))?;
        let mut reply = Reader::new(&reply);
        let malformed = |_| "its process answered with nonsense".to_string();
        if reply.u8().map_err(malformed)? != 1 {
            return Err(reply.str().map_err(malformed)?.to_owned());
        }
        let (abi_version, flags) = (reply.u32().map_err(malformed)?, reply.u32().map_err(malformed)?);
        let mut text = Vec::new();
        for _ in 0..3 {
            text.push(reply.str().map_err(malformed)?.to_owned());
        }
        for _ in 0..reply.count(4).map_err(malformed)? {
            text.push(reply.str().map_err(malformed)?.to_owned());
        }
        let capabilities: Vec<PcStr> = text[3..].iter().map(|text| PcStr::from_borrowed(text)).collect();
        let descriptor = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version,
            id: PcStr::from_borrowed(&text[0]),
            name: PcStr::from_borrowed(&text[1]),
            version: PcStr::from_borrowed(&text[2]),
            capabilities: capabilities.as_ptr(),
            capability_count: capabilities.len() as u32,
            flags,
            init: sandbox_init,
            start: sandbox_start,
            stop: sandbox_stop,
            destroy: sandbox_destroy,
        };
        let described = self
            .0
            .described
            .get_or_init(|| Box::new(Described { _text: text, _capabilities: capabilities, descriptor }));
        Ok(&described.descriptor)
    }

    /// Why the process is no longer running, if it is not.
    pub fn exit_reason(&self) -> Option<String> {
        if !self.0.gone.load(Ordering::Acquire) {
            return None;
        }
        Some(
            self.0
                .reason
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .unwrap_or_else(|| "it stopped unexpectedly".into()),
        )
    }

    pub fn process_id(&self) -> u32 {
        self.0.process.id()
    }

    /// Ends the process.
    pub fn kill(&self, reason: &str) {
        self.0.kill(reason);
    }

    /// The sandbox as one pointer, which is also the plugin's instance.
    pub fn into_raw(self) -> *mut c_void {
        Arc::into_raw(self.0).cast_mut().cast()
    }

    /// # Safety
    /// `pointer` must come from `into_raw` and not have been released.
    pub unsafe fn borrow_raw(pointer: *mut c_void) -> Option<Self> {
        // SAFETY: guaranteed by the caller.
        unsafe { sandbox_of(pointer) }.map(Self)
    }

    /// Ends the process and gives up the reference `into_raw` kept. False
    /// if the host is still in the middle of something the plugin asked
    /// for, and so must keep what it lent the plugin.
    ///
    /// # Safety
    /// `pointer` must come from `into_raw` and is not to be used again.
    pub unsafe fn release_raw(pointer: *mut c_void) -> bool {
        if pointer.is_null() {
            return true;
        }
        // SAFETY: guaranteed by the caller.
        let sandbox = unsafe { Arc::from_raw(pointer.cast::<Inner>()) };
        sandbox.close("it was unloaded")
    }
}

impl Inner {
    /// Makes a link for one more of the plugin's threads, with a thread
    /// here to answer it until that one is done.
    ///
    /// A plugin with more threads than any plugin has a use for gets no
    /// more: each link is a thread of the host's.
    fn accept(self: &Arc<Self>) -> Option<(u64, u64)> {
        /// One of a plugin's links, counted until dropped.
        struct Counted(Arc<Inner>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.links.fetch_sub(1, Ordering::AcqRel);
            }
        }
        if self.links.fetch_add(1, Ordering::AcqRel) >= MOST_LINKS {
            self.links.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        let counted = Counted(Arc::clone(self));
        let (near, far) = Link::new().ok()?;
        let near = near.limited(&self.budget);
        let given = far.give(self.process.handle()).ok()?;
        thread::Builder::new()
            .name("plugin-api".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let serving = &counted.0;
                near.serve(serving.owner, &|method, call, reply| serving.serve(method, call, reply));
            })
            .ok()?;
        Some(given)
    }
}

/// Where the plugin process's program is when it sits beside `module`.
pub fn runner_beside(module: &Path) -> PathBuf {
    module.with_file_name("protoncord-plugin.exe")
}
