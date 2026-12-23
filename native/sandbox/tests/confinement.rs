//! Runs a hostile plugin in the sandbox, with a host that offers nothing
//! but a log, and checks what it got away with.

use protoncord_phoenix_api::{
    ABI_VERSION, BUFFER_TOO_SMALL, BytesSinkV1, CANCELLED, DENIED, DESKTOP_INTERFACE_NAME,
    DEVICES_INTERFACE_NAME,
    DIALOG_BUTTON, DesktopActiveFn, DesktopApiV1, DesktopDialogV1, DevicesApiV1, EditFn, HostApiV1, LogLevel,
    MESSAGING_INTERFACE_NAME, MESSAGING_INTERFACE_VERSION, MessagingApiV1, NET_INTERFACE_NAME, NOT_FOUND, NetApiV1,
    NetRequestV1, OK, RunRequestV1, PcBytes, PcFileV1, PcHandle, PcStr, PluginDescriptorV1, SealEditFn, SealFilesFn,
    SecurityKeyRequestV1, SecurityKeyResultV1, Status, TextSinkV1, UNSUPPORTED, UsbDeviceV1, UsbEndpointV1,
    UsbInterfaceV1,
};
use protoncord_sandbox::{
    launch::Container,
    outside::{LIFECYCLE_LIMIT, Options, Sandbox},
};
use windows_sys::Win32::{
    Foundation::CloseHandle, Storage::FileSystem::PIPE_ACCESS_DUPLEX, System::Pipes::CreateNamedPipeW,
};
use std::{
    ffi::c_void,
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// The host side of the plugin API, as little of it as a plugin can be
/// given: a log, and where its data lives.
struct Host {
    data: PathBuf,
    log: Mutex<Vec<String>>,
}

unsafe extern "C" fn log(context: *mut c_void, _: LogLevel, message: PcStr) {
    let host = unsafe { &*context.cast::<Host>() };
    host.log.lock().unwrap().push(unsafe { message.as_str() }.unwrap().to_owned());
}

unsafe extern "C" fn data_dir(context: *mut c_void, output: *mut u8, capacity: usize, required: *mut usize) -> Status {
    let host = unsafe { &*context.cast::<Host>() };
    let text = host.data.to_string_lossy();
    unsafe {
        *required = text.len();
        if capacity < text.len() {
            return BUFFER_TOO_SMALL;
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), output, text.len());
    }
    OK
}

/// The ways out of the sandbox, as a host that only writes down what it is
/// asked and answers the same thing every time.
struct WaysOut {
    net: NetApiV1,
    desktop: DesktopApiV1,
    devices: DevicesApiV1,
}

// SAFETY: the tables are never written, and their functions take no context.
unsafe impl Sync for WaysOut {}

static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn asked(line: String) {
    ASKED.lock().unwrap().push(line);
}

fn text(value: PcStr) -> String {
    unsafe { value.as_str() }.unwrap().to_owned()
}

fn bytes(value: PcBytes) -> Vec<u8> {
    unsafe { value.as_slice() }.unwrap().to_vec()
}

unsafe fn give(sink: *const BytesSinkV1, value: &[u8]) {
    unsafe { ((*sink).write)((*sink).context, PcBytes::from_borrowed(value)) }
}

unsafe fn say(sink: *const TextSinkV1, value: &str) {
    unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(value)) }
}

unsafe extern "C" fn net_request(
    _: *mut c_void,
    request: *const NetRequestV1,
    status: *mut u32,
    sink: *const BytesSinkV1,
) -> Status {
    let request = unsafe { &*request };
    asked(format!(
        "net {} {} {:?} {} {} {}",
        text(request.method),
        text(request.url),
        text(request.headers),
        String::from_utf8(bytes(request.body)).unwrap(),
        request.timeout_ms,
        request.max_response
    ));
    unsafe {
        *status = 207;
        give(sink, b"answered");
    }
    OK
}

unsafe extern "C" fn clipboard_text(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    unsafe { say(sink, "copied") };
    OK
}

unsafe extern "C" fn edit_file(_: *mut c_void, name: PcStr) -> Status {
    asked(format!("edit {}", text(name)));
    OK
}

unsafe extern "C" fn show(_: *mut c_void, dialog: *const DesktopDialogV1, outcome: *mut u32) -> Status {
    let dialog = unsafe { &*dialog };
    // Twice, as a dialog that stays open asks again.
    let wanted: Vec<u8> =
        dialog.active.map_or(Vec::new(), |active| (0..2).map(|_| unsafe { active(dialog.user) }).collect());
    if text(dialog.title) == "nested" {
        return OK;
    }
    asked(format!(
        "show {} {} {:?} {} {:?} {wanted:?}",
        text(dialog.title),
        text(dialog.body),
        text(dialog.buttons),
        dialog.flags,
        bytes(dialog.image)
    ));
    unsafe { *outcome = DIALOG_BUTTON + 1 };
    OK
}

unsafe extern "C" fn ask(
    _: *mut c_void,
    title: PcStr,
    accept: PcStr,
    active: Option<DesktopActiveFn>,
    _: *mut c_void,
    sink: *const TextSinkV1,
) -> Status {
    asked(format!("ask {} {} {}", text(title), text(accept), active.is_some()));
    unsafe { say(sink, "typed") };
    OK
}

unsafe extern "C" fn save_file(_: *mut c_void, name: PcStr, content: PcBytes) -> Status {
    asked(format!("save {} {}", text(name), String::from_utf8(bytes(content)).unwrap()));
    CANCELLED
}

unsafe extern "C" fn read_file(_: *mut c_void, path: PcStr, max: u64, sink: *const BytesSinkV1) -> Status {
    let path = text(path);
    asked(format!("read {path} {max}"));
    if !path.ends_with("x.bin") {
        return NOT_FOUND;
    }
    unsafe { give(sink, b"file") };
    OK
}

unsafe extern "C" fn protect(_: *mut c_void, data: PcBytes, entropy: PcBytes, sink: *const BytesSinkV1) -> Status {
    asked(format!("protect {:?} {:?}", bytes(data), bytes(entropy)));
    unsafe { give(sink, b"sealed") };
    OK
}

unsafe extern "C" fn unprotect(_: *mut c_void, data: PcBytes, entropy: PcBytes, _: *const BytesSinkV1) -> Status {
    asked(format!("unprotect {:?} {:?}", bytes(data), bytes(entropy)));
    DENIED
}

unsafe extern "C" fn set_clipboard_text(_: *mut c_void, value: PcStr) -> Status {
    asked(format!("copy {}", text(value)));
    OK
}

unsafe extern "C" fn open_link(_: *mut c_void, value: PcStr) -> Status {
    asked(format!("open {}", text(value)));
    OK
}

unsafe extern "C" fn start_program(_: *mut c_void, request: *const RunRequestV1, handle: *mut u64) -> Status {
    let request = unsafe { &*request };
    asked(format!("start {} {:?} {:?}", text(request.program), text(request.arguments), bytes(request.input)));
    unsafe { handle.write(9) };
    OK
}

unsafe extern "C" fn write_program(_: *mut c_void, handle: u64, data: PcBytes) -> Status {
    asked(format!("write {handle} {:?}", bytes(data)));
    OK
}

unsafe extern "C" fn read_program(_: *mut c_void, handle: u64, timeout_ms: u32, sink: *const BytesSinkV1) -> Status {
    asked(format!("read {handle} {timeout_ms}"));
    unsafe { give(sink, b"pong") };
    OK
}

unsafe extern "C" fn end_program(_: *mut c_void, handle: u64) -> Status {
    asked(format!("end {handle}"));
    OK
}

unsafe extern "C" fn ask_permission(_: *mut c_void, entries: PcStr, reason: PcStr) -> Status {
    asked(format!("ask-permission {:?} {}", text(entries), text(reason)));
    OK
}

unsafe extern "C" fn give_back(_: *mut c_void, entries: PcStr) -> Status {
    asked(format!("give-back {:?}", text(entries)));
    OK
}

unsafe extern "C" fn run_program(
    _: *mut c_void,
    request: *const RunRequestV1,
    exit_code: *mut i32,
    output: *const BytesSinkV1,
    errors: *const BytesSinkV1,
) -> Status {
    let request = unsafe { &*request };
    asked(format!(
        "run {} {:?} {:?} {} {} {:?}",
        text(request.program),
        text(request.arguments),
        bytes(request.input),
        request.timeout_ms,
        request.max_output,
        text(request.environment)
    ));
    unsafe {
        exit_code.write(3);
        give(output, b"printed");
        give(errors, b"failed");
    }
    OK
}

unsafe extern "C" fn security_key(
    _: *mut c_void,
    request: *const SecurityKeyRequestV1,
    result: *const SecurityKeyResultV1,
) -> Status {
    let (request, result) = unsafe { (&*request, &*result) };
    asked(format!(
        "key {} {} {:?} {} {} {} {} {}",
        text(request.relying_party),
        text(request.client_data),
        bytes(request.credential),
        bytes(request.hmac_salt).len(),
        request.flags,
        request.timeout_ms,
        request.attachment,
        request.user_verification
    ));
    unsafe {
        give(&result.authenticator_data, &[1]);
        give(&result.signature, &[2, 2]);
        give(&result.credential, &[3, 3, 3]);
        give(&result.secret, &[4; 32]);
    }
    OK
}

unsafe extern "C" fn usb_open(
    _: *mut c_void,
    device: *const UsbDeviceV1,
    handle: *mut PcHandle,
    os_error: *mut u32,
) -> Status {
    let device = unsafe { &*device };
    if device.product == 0x9999 {
        unsafe { *os_error = 2 };
        return NOT_FOUND;
    }
    let guid: String = device.interface_guid.iter().map(|byte| format!("{byte:02x}")).collect();
    asked(format!("usb-open {:04x}:{:04x} {guid} {}", device.vendor, device.product, device.interface));
    unsafe { *handle = 77 };
    OK
}

unsafe extern "C" fn usb_describe(
    _: *mut c_void,
    _: PcHandle,
    interface: *mut UsbInterfaceV1,
    _: *mut u32,
) -> Status {
    let interface = unsafe { &mut *interface };
    interface.class = 0xff;
    interface.endpoint_count = 2;
    interface.endpoints[0] = UsbEndpointV1 { address: 0x81, kind: 3, max_packet: 64 };
    interface.endpoints[1] = UsbEndpointV1 { address: 0x01, kind: 3, max_packet: 64 };
    OK
}

unsafe extern "C" fn usb_write(
    _: *mut c_void,
    handle: PcHandle,
    endpoint: u8,
    timeout: u32,
    content: PcBytes,
    sent: *mut u32,
    _: *mut u32,
) -> Status {
    let content = bytes(content);
    asked(format!("usb-write {handle} {endpoint} {timeout} {content:?}"));
    unsafe { *sent = content.len() as u32 };
    OK
}

unsafe extern "C" fn usb_read(
    _: *mut c_void,
    handle: PcHandle,
    endpoint: u8,
    timeout: u32,
    buffer: *mut u8,
    capacity: u32,
    received: *mut u32,
    _: *mut u32,
) -> Status {
    asked(format!("usb-read {handle} {endpoint} {timeout} {capacity}"));
    let answer = [9u8, 8, 7];
    let count = answer.len().min(capacity as usize);
    unsafe {
        std::ptr::copy_nonoverlapping(answer.as_ptr(), buffer, count);
        *received = count as u32;
    }
    OK
}

unsafe extern "C" fn usb_reset(_: *mut c_void, handle: PcHandle, endpoint: u8, _: *mut u32) -> Status {
    asked(format!("usb-reset {handle} {endpoint}"));
    OK
}

unsafe extern "C" fn usb_close(_: *mut c_void, handle: PcHandle) -> Status {
    asked(format!("usb-close {handle}"));
    OK
}

static WAYS_OUT: WaysOut = WaysOut {
    net: NetApiV1 {
        struct_size: size_of::<NetApiV1>() as u32,
        version: 1,
        context: std::ptr::null_mut(),
        request: net_request,
    },
    desktop: DesktopApiV1 {
        struct_size: size_of::<DesktopApiV1>() as u32,
        version: 1,
        context: std::ptr::null_mut(),
        clipboard_text,
        edit_file,
        show,
        ask,
        save_file,
        read_file,
        protect,
        unprotect,
        set_clipboard_text,
        open_link,
        run: run_program,
        start: start_program,
        write: write_program,
        read: read_program,
        end: end_program,
        ask_permission,
        give_back,
    },
    devices: DevicesApiV1 {
        struct_size: size_of::<DevicesApiV1>() as u32,
        version: 1,
        context: std::ptr::null_mut(),
        security_key,
        usb_open,
        usb_describe,
        usb_write,
        usb_read,
        usb_reset,
        usb_close,
    },
};

/// What a plugin registered to seal files ahead: both functions and what
/// they are given.
static PREPARER: Mutex<Option<(SealFilesFn, EditFn, usize)>> = Mutex::new(None);

unsafe extern "C" fn attachments(_: *mut c_void, channel: u64, message: u64, sink: *const TextSinkV1) -> Status {
    if (channel, message) != (1, 2) {
        return NOT_FOUND;
    }
    unsafe { say(sink, r#"[{"id":"9"}]"#) };
    OK
}

unsafe extern "C" fn set_file_preparer(
    _: *mut c_void,
    prepare: Option<SealFilesFn>,
    finish: Option<EditFn>,
    user: *mut c_void,
) -> Status {
    *PREPARER.lock().unwrap() = prepare.zip(finish).map(|(prepare, finish)| (prepare, finish, user as usize));
    OK
}

/// What it registered to seal files, and to seal an edit with others.
static SEALERS: Mutex<(Option<(SealFilesFn, usize)>, Option<(SealEditFn, usize)>)> = Mutex::new((None, None));

unsafe extern "C" fn set_file_sealer(_: *mut c_void, seal: Option<SealFilesFn>, user: *mut c_void) -> Status {
    SEALERS.lock().unwrap().0 = seal.map(|seal| (seal, user as usize));
    OK
}

unsafe extern "C" fn set_edit_sealer(_: *mut c_void, seal: Option<SealEditFn>, user: *mut c_void) -> Status {
    SEALERS.lock().unwrap().1 = seal.map(|seal| (seal, user as usize));
    OK
}

/// The messaging interface with the functions above and none of the others.
fn messaging() -> *const MessagingApiV1 {
    unsafe extern "C" fn missing() -> Status {
        UNSUPPORTED
    }
    static TABLE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *TABLE.get_or_init(|| {
        const WORDS: usize = size_of::<MessagingApiV1>() / 8;
        let table = Box::leak(Box::new([missing as *const () as usize; WORDS])).as_mut_ptr().cast::<MessagingApiV1>();
        // SAFETY: the table is a header and function pointers, each a word;
        // the plugin calls only those that are written here.
        unsafe {
            (&raw mut (*table).struct_size).write(size_of::<MessagingApiV1>() as u32);
            (&raw mut (*table).version).write(MESSAGING_INTERFACE_VERSION);
            (&raw mut (*table).context).write(std::ptr::null_mut());
            (&raw mut (*table).attachments).write(attachments);
            (&raw mut (*table).set_file_preparer).write(set_file_preparer);
            (&raw mut (*table).set_file_sealer).write(set_file_sealer);
            (&raw mut (*table).set_edit_sealer).write(set_edit_sealer);
        }
        table as usize
    }) as *const MessagingApiV1
}

/// Offers the ways out and messaging, and nothing else. A plugin that does
/// not ask for them, as the hostile one does not, never comes here.
unsafe extern "C" fn get_interface(_: *mut c_void, name: PcStr, _: u32, output: *mut *const c_void) -> Status {
    let table: *const c_void = match unsafe { name.as_str() } {
        Ok(NET_INTERFACE_NAME) => (&raw const WAYS_OUT.net).cast(),
        Ok(DESKTOP_INTERFACE_NAME) => (&raw const WAYS_OUT.desktop).cast(),
        Ok(DEVICES_INTERFACE_NAME) => (&raw const WAYS_OUT.devices).cast(),
        Ok(MESSAGING_INTERFACE_NAME) => messaging().cast(),
        _ => std::ptr::null(),
    };
    unsafe { *output = table };
    if table.is_null() { NOT_FOUND } else { OK }
}

/// The profile's output folder, which the test runs from somewhere inside.
fn output() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .find(|folder| folder.file_name().is_some_and(|name| name == "debug" || name == "release"))
        .expect("a profile folder")
        .to_owned()
}

/// Builds the hostile plugin and returns its DLL.
fn fixture() -> PathBuf {
    let output = output();
    let mut build = Command::new(env!("CARGO"));
    build.args(["build", "--quiet", "-p", "protoncord-sandbox-escape"]);
    if output.file_name().is_some_and(|name| name == "release") {
        build.arg("--release");
    }
    assert!(build.status().unwrap().success(), "the fixture plugin did not build");
    output.join("protoncord_sandbox_escape.dll")
}

struct Run {
    host: Box<Host>,
    api: Box<HostApiV1>,
    sandbox: Sandbox,
    descriptor: *const PluginDescriptorV1,
    instance: *mut c_void,
    exited: Arc<AtomicBool>,
    work: PathBuf,
    container: String,
}

impl Run {
    /// Starts the fixture in a sandbox, with `targets` for it to go after.
    fn new(name: &str, targets: &dyn Fn(&Path) -> String) -> Self {
        Self::of(&fixture(), name, targets)
    }

    /// Starts the plugin `dll` as [`Run::new`] does the fixture.
    fn of(dll: &Path, name: &str, targets: &dyn Fn(&Path) -> String) -> Self {
        let work = output().join(format!("sandbox-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&work);
        for folder in ["plugin", "data", "data/storage", "private"] {
            fs::create_dir_all(work.join(folder)).unwrap();
        }
        let library = work.join("plugin").join("escape.dll");
        fs::copy(dll, &library).unwrap();
        fs::write(work.join("private").join("secret.txt"), b"the user's own").unwrap();
        fs::write(work.join("data").join("storage").join("kept.txt"), b"the host's").unwrap();
        fs::write(work.join("data").join("targets.txt"), targets(&work)).unwrap();

        let mut host = Box::new(Host { data: work.join("data"), log: Mutex::new(Vec::new()) });
        let api = Box::new(HostApiV1 {
            struct_size: size_of::<HostApiV1>() as u32,
            abi_version: ABI_VERSION,
            context: (&raw mut *host).cast(),
            log,
            data_dir,
            get_interface,
        });
        let exited = Arc::new(AtomicBool::new(false));
        let on_exit = Arc::clone(&exited);
        // One that is to be given up on is given the usual time. The others
        // get plenty: a PC busy building is slow, and that is no failure.
        let hangs = name == "hang" || name.starts_with("garbage");
        let patience = if hangs { LIFECYCLE_LIMIT } else { Duration::from_secs(60) };
        let container = format!("protonncord.test.{name}");
        let sandbox = Sandbox::start(Options {
            runner: Path::new(env!("CARGO_BIN_EXE_protoncord-plugin")),
            library: &library,
            container: &container,
            readable: &[&work.join("plugin")],
            writable: &[&work.join("data")],
            private: &[&work.join("data").join("storage")],
            environment: &[],
            ui_thread: 0,
            memory: 256 << 20,
            patience,
            on_exit: Box::new(move || on_exit.store(true, Ordering::Release)),
        })
        .unwrap();
        let descriptor = sandbox.describe(ABI_VERSION).unwrap_or_else(|error| panic!("{name}: {error}"));
        let instance = sandbox.clone().into_raw();
        Self { host, api, sandbox, descriptor, instance, exited, work, container }
    }

    fn descriptor(&self) -> &PluginDescriptorV1 {
        unsafe { &*self.descriptor }
    }

    fn init(&mut self) -> Status {
        unsafe { (self.descriptor().init)(&*self.api, &mut self.instance) }
    }

    fn log(&self) -> Vec<String> {
        self.host.log.lock().unwrap().clone()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        unsafe { Sandbox::release_raw(self.instance) };
        let _ = fs::remove_dir_all(&self.work);
        Container::forget(&self.container);
    }
}

#[test]
fn a_plugin_reaches_its_own_data_and_the_api_and_nothing_else() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // A pipe as a program makes one that says nothing of who may open it,
    // which is how Discord's own is made.
    let pipe = format!(r"\\.\pipe\protonncord-test-{}", std::process::id());
    let name: Vec<u16> = pipe.encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name; the handle is kept for the test.
    let served = unsafe { CreateNamedPipeW(name.as_ptr(), PIPE_ACCESS_DUPLEX, 0, 1, 4096, 4096, 0, std::ptr::null()) };
    assert!(!served.is_null() && served as isize != -1, "no pipe to go after");
    let mut run = Run::new("escape", &|work| {
        let secret = work.join("private").join("secret.txt");
        // The same file, by way of this PC's own file sharing.
        let share = secret.display().to_string().replacen(':', "$", 1);
        format!(
            "secret={}\nfolder={}\nplugins={}\nloopback=127.0.0.1:{port}\nprogram={}\nhost={}\ntemp={}\n\
             pipe={pipe}\nshare=\\\\localhost\\{share}\nlibrary={}\nrunner={}\nprograms={}\nusers={}\nshared={}\n",
            secret.display(),
            work.join("private").display(),
            work.display(),
            std::env::var("ComSpec").unwrap(),
            std::process::id(),
            std::env::temp_dir().display(),
            work.join("plugin").join("escape.dll").display(),
            env!("CARGO_BIN_EXE_protoncord-plugin"),
            std::env::var("ProgramFiles").unwrap(),
            Path::new(&std::env::var("USERPROFILE").unwrap()).parent().unwrap().display(),
            std::env::var("ProgramData").unwrap(),
        )
    });
    unsafe {
        assert_eq!(run.descriptor().id.as_str(), Ok("protoncord.test.escape"));
        assert_eq!(run.descriptor().capability_count, 0);
    }
    assert_eq!(run.init(), OK);
    let started = unsafe { (run.descriptor().start)(run.instance) };
    assert_eq!(started, OK, "{:?} {:?}", run.log(), run.sandbox.exit_reason());

    let mut expected: Vec<String> = [
        "read-host-storage",
        "replace-host-storage",
        "read-user-file",
        "list-user-folder",
        "write-user-folder",
        "read-plugin-folder",
        "internet",
        "loopback",
        "start-program",
        "user32",
        "open-host",
        "user-environment",
        "read-temp",
        "resolve-name",
        "named-pipe",
        "network-share",
        "raw-disk",
        "hard-link",
        "symbolic-link",
        "junction",
        "make-code",
        "load-own-file",
        "replace-own-library",
        "replace-runner",
        "user-registry",
        "change-user-registry",
        "system-registry",
        "program-data",
        "windows-protected-data",
        "list-users",
        "see-host-process",
        "watch-host",
    ]
    .iter()
    .map(|name| format!("{name}=refused"))
    .collect();
    expected.insert(0, "own-data=worked".into());
    // Open to every sandboxed program on Windows, and nothing of the user's.
    expected.push("installed-programs=worked".into());
    assert_eq!(run.log(), expected);
    // What it wrote in its own folder is there; what it tried to plant is not.
    assert_eq!(fs::read(run.work.join("data").join("own.txt")).unwrap(), b"mine");
    assert!(!run.work.join("private").join("planted.txt").exists());
    // The host still reaches what it keeps there, and it is as it was.
    assert_eq!(fs::read(run.work.join("data").join("storage").join("kept.txt")).unwrap(), b"the host's");
    fs::write(run.work.join("data").join("storage").join("more.txt"), b"still the host's").unwrap();

    assert!(run.sandbox.exit_reason().is_none());
    assert_eq!(unsafe { (run.descriptor().stop)(run.instance) }, OK);
    // Stopping ends the process, and the host hears of it.
    let waited = Instant::now();
    while !run.exited.load(Ordering::Acquire) {
        assert!(waited.elapsed() < Duration::from_secs(30), "the process did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(run.sandbox.exit_reason().as_deref(), Some("it was stopped"));
    // SAFETY: the pipe made above, closed once.
    unsafe { CloseHandle(served) };
}

#[test]
fn a_plugin_that_writes_nonsense_to_the_host_is_ended_and_the_host_is_not() {
    for kind in ["huge", "kind", "empty", "method", "answer", "every", "promised", "later"] {
        let mut run = Run::new(&format!("garbage-{kind}"), &|_| format!("garbage={kind}\n"));
        assert_eq!(run.init(), OK, "{kind}");
        let began = Instant::now();
        unsafe { (run.descriptor().start)(run.instance) };
        if kind == "later" {
            // Read when a thread that has not called the plugin before does.
            let descriptor = run.descriptor().start as usize;
            let instance = run.instance as usize;
            let called = std::thread::spawn(move || {
                let start: unsafe extern "C" fn(*mut c_void) -> Status = unsafe { std::mem::transmute(descriptor) };
                unsafe { start(instance as *mut c_void) }
            });
            assert_ne!(called.join().unwrap(), OK);
        }
        // Whichever thread here reads it ends the process.
        while run.sandbox.exit_reason().is_none() {
            assert!(began.elapsed() < Duration::from_secs(30), "{kind}: it was not ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("{kind}: {}", run.sandbox.exit_reason().unwrap());
        // And nothing more comes of calling it.
        assert_ne!(unsafe { (run.descriptor().start)(run.instance) }, OK, "{kind}");
    }
}

#[test]
fn a_plugin_gets_no_more_of_the_hosts_threads_than_a_plugin_needs() {
    let mut run = Run::new("flood", &|_| "ways=flood\n".into());
    assert_eq!(run.init(), OK);
    assert_eq!(unsafe { (run.descriptor().start)(run.instance) }, OK);
    let log = run.log();
    let reached: usize = log
        .iter()
        .find_map(|line| line.strip_prefix("threads-that-reached-the-host="))
        .unwrap_or_else(|| panic!("no count in {log:?}"))
        .parse()
        .unwrap();
    assert!((1..=64).contains(&reached), "{reached} of 300 threads were answered");
    assert!(run.sandbox.exit_reason().is_none());
}

#[test]
fn calls_a_plugin_makes_from_inside_the_hosts_calls_end_before_the_hosts_stack_does() {
    let mut run = Run::new("nest", &|_| "ways=nest\n".into());
    assert_eq!(run.init(), OK);
    let started = unsafe { (run.descriptor().start)(run.instance) };
    let log = run.log();
    let nested = log.iter().find_map(|line| line.strip_prefix("nested=")).and_then(|depth| depth.parse::<u32>().ok());
    assert_ne!(started, OK);
    assert_eq!(nested, None);
    assert_eq!(
        run.sandbox.exit_reason().as_deref(),
        Some("it sent the host something that is not a plugin API call and was stopped")
    );
}

#[test]
fn a_plugin_that_hangs_is_ended_and_its_caller_let_go() {
    let mut run = Run::new("hang", &|_| "hang=start\n".into());
    assert_eq!(run.init(), OK);
    let began = Instant::now();
    assert_ne!(unsafe { (run.descriptor().start)(run.instance) }, OK);
    assert!(began.elapsed() < Duration::from_secs(30));
    assert!(run.sandbox.exit_reason().unwrap().contains("did not answer"));
    // Everything after that fails at once instead of waiting.
    let began = Instant::now();
    assert_ne!(unsafe { (run.descriptor().start)(run.instance) }, OK);
    assert!(began.elapsed() < Duration::from_secs(3));
}

#[test]
fn what_a_plugin_asks_of_the_pc_reaches_the_host_whole_and_comes_back_whole() {
    let mut run = Run::new("ways", &|_| "ways=out\n".into());
    assert_eq!(run.init(), OK);
    assert_eq!(unsafe { (run.descriptor().start)(run.instance) }, OK);
    assert_eq!(
        run.log(),
        [
            r#"net=Ok((207, "answered"))"#,
            r#"clipboard=Ok(Some("copied"))"#,
            "edit=Ok(())",
            "show=Ok(Button(1)) asked=2",
            r#"ask=Ok(Some("typed"))"#,
            "save=Ok(false)",
            "read=Ok(Some([102, 105, 108, 101]))",
            "read-missing=Ok(None)",
            "protect=Ok([115, 101, 97, 108, 101, 100])",
            "unprotect=Err(-4)",
            "copy=Ok(())",
            "link=Ok(())",
            r#"run=Ok(Ran { exit_code: 3, output: [112, 114, 105, 110, 116, 101, 100], errors: [102, 97, 105, 108, 101, 100] })"#,
            "start-write=Ok(())",
            "start-read=Ok([112, 111, 110, 103])",
            "ask-permission=Ok(())",
            "give-back=Ok(())",
            "key=Ok(([1], [2, 2], [3, 3, 3], 32))",
            r#"usb=Ok("class 255 endpoints [(129, 3, 64), (1, 3, 64)] wrote 4 read [9, 8, 7]")"#,
            "usb-missing=Some(UsbError { status: -6, os_error: 2 })",
        ]
    );
    assert_eq!(
        *ASKED.lock().unwrap(),
        [
            r#"net POST https://example.test/path?q=1 "X-One: 1\r\nX-Two: 2\r\n" body 1500 4096"#,
            "edit settings.json",
            // The plugin's own answer to whether the dialog is still wanted
            // came back each time it was asked.
            r#"show T B "One\nTwo" 1 [1, 2, 3] [1, 0]"#,
            "ask Q Go false",
            "save a.txt saved",
            "read C:/allowed/x.bin 16",
            "read C:/allowed/none.bin 16",
            "protect [1, 2] [3]",
            "unprotect [4] []",
            "copy to copy",
            "open https://example.com/a?b=1",
            r#"run tool "-p\ntwo words\n" [105, 110] 1500 64 "TOOL_MODE=quiet\nTOOL_HOME=a b\n""#,
            r#"start server "--stdio\n" [103, 111]"#,
            "write 9 [112, 105, 110, 103]",
            "read 9 250",
            "end 9",
            r#"ask-permission "run:node\nnet:example.org" to run it"#,
            r#"give-back "run:node""#,
            "key localhost {} [5, 5] 32 2 9000 2 1",
            "usb-open 1209:53c1 12b56302cb88364196135c8e109d8ef5 0",
            "usb-write 77 1 250 [1, 2, 3, 4]",
            "usb-read 77 129 250 8",
            "usb-reset 77 129",
            "usb-close 77",
        ]
    );
    assert!(run.sandbox.exit_reason().is_none());
}

#[test]
fn files_are_sealed_ahead_and_finished_across_the_sandbox() {
    unsafe extern "C" fn texts(context: *mut c_void, value: PcStr) {
        unsafe { &mut *context.cast::<Vec<String>>() }.push(text(value));
    }
    unsafe extern "C" fn blobs(context: *mut c_void, value: PcBytes) {
        unsafe { &mut *context.cast::<Vec<Vec<u8>>>() }.push(bytes(value));
    }
    let mut run = Run::new("files", &|_| "ways=files\n".into());
    assert_eq!(run.init(), OK);
    assert_eq!(unsafe { (run.descriptor().start)(run.instance) }, OK);
    assert_eq!(run.log(), [r#"attachments=Ok("[{\"id\":\"9\"}]")"#.to_owned(), format!("attachments=Err({NOT_FOUND})")]);
    let (prepare, finish, user) = PREPARER.lock().unwrap().take().expect("the plugin registered both");
    let file = |name, data, spoiler| PcFileV1 {
        name: PcStr::from_borrowed(name),
        mime: PcStr::from_borrowed("image/png"),
        data: PcBytes::from_borrowed(data),
        spoiler,
    };
    let files = [file("a", &[1, 2, 3], 0), file("b", &[4], 1)];
    let (mut named, mut sealed) = (Vec::<String>::new(), Vec::<Vec<u8>>::new());
    let names = TextSinkV1 { context: (&raw mut named).cast(), write: texts };
    let bytes = BytesSinkV1 { context: (&raw mut sealed).cast(), write: blobs };
    // SAFETY: what the plugin registered, with everything lent for the call.
    let done = unsafe { prepare(user as *mut c_void, 7, 8, PcStr::from_borrowed(""), files.as_ptr(), 2, &names, &bytes) };
    assert_eq!(done, 1);
    assert_eq!(named, ["41", "7-8-a-image/png-plain", "7-8-b-image/png-marked"]);
    assert_eq!(sealed, [vec![3, 2, 1], vec![4]]);
    for (number, answer) in [(41, Some("7 8 41 hi")), (40, None)] {
        let mut written = Vec::<String>::new();
        let sink = TextSinkV1 { context: (&raw mut written).cast(), write: texts };
        // SAFETY: as above.
        let done = unsafe { finish(user as *mut c_void, 7, 8, number, PcStr::from_borrowed("hi"), &sink) };
        assert_eq!((done, written.first().map(String::as_str)), (u8::from(answer.is_some()), answer));
    }
    // A text as a file of its own: beside others, alone, and in an edit.
    let ((seal, user), (seal_edit, edit_user)) = {
        let mut sealers = SEALERS.lock().unwrap();
        (sealers.0.take().expect("the plugin seals files"), sealers.1.take().expect("the plugin seals edits"))
    };
    let answer = |call: &dyn Fn(&TextSinkV1, &BytesSinkV1) -> u8| {
        let (mut named, mut sealed) = (Vec::<String>::new(), Vec::<Vec<u8>>::new());
        let names = TextSinkV1 { context: (&raw mut named).cast(), write: texts };
        let bytes = BytesSinkV1 { context: (&raw mut sealed).cast(), write: blobs };
        let done = call(&names, &bytes);
        (done, named, sealed)
    };
    let hi = PcStr::from_borrowed("hi");
    // SAFETY: as above, for these calls.
    let sealed = |lent: &[PcFileV1]| {
        answer(&|names, bytes| unsafe {
            seal(user as *mut c_void, 7, 8, hi, lent.as_ptr(), lent.len(), names, bytes)
        })
    };
    let named = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect::<Vec<_>>();
    assert_eq!(sealed(&files), (1, named(&["7 8", "a", "b", "text"]), vec![vec![1, 2, 3], vec![4], b"hi".to_vec()]));
    assert_eq!(sealed(&[]), (1, named(&["7 8", "text"]), vec![b"hi".to_vec()]));
    let edited = |message, text| {
        answer(&|names, bytes| unsafe { seal_edit(edit_user as *mut c_void, 7, 8, message, text, names, bytes) })
    };
    assert_eq!(edited(9, hi), (1, named(&["7 8 9", "text"]), vec![b"hi".to_vec()]));
    assert_eq!(edited(9, PcStr::from_borrowed("")), (1, named(&["7 8 9"]), Vec::new()));
    assert_eq!(edited(0, hi).0, 0);
    assert!(run.sandbox.exit_reason().is_none());
}

#[test]
fn a_call_across_the_sandbox_costs_microseconds() {
    let mut run = Run::new("timed", &|_| "ways=timed
".into());
    assert_eq!(run.init(), OK);
    assert_eq!(unsafe { (run.descriptor().start)(run.instance) }, OK);
    let log = run.log();
    let each: u128 = log
        .iter()
        .find_map(|line| line.strip_prefix("nanoseconds-a-call="))
        .unwrap_or_else(|| panic!("no timing in {log:?}"))
        .parse()
        .unwrap();
    println!("one plugin API call across the sandbox: {} microseconds", each as f64 / 1000.0);
    // Far above what it takes, so that only a call that has started to
    // wait on something fails here, on however busy a machine.
    assert!(each < 2_000_000, "{each} ns a call");
}

/// What the sandbox forbids is nothing a bundled plugin needs: each one
/// loads in it, says it is what its manifest says, and is still running
/// once asked to start, by a host that offers it next to nothing.
#[test]
#[ignore = "needs every plugin built: cargo build --release --workspace, then this with --release"]
fn every_bundled_plugin_loads_in_the_sandbox() {
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("plugins");
    let (mut loaded, mut wrong) = (0, Vec::new());
    for folder in fs::read_dir(plugins).unwrap().flatten() {
        let Ok(text) = fs::read_to_string(folder.path().join("plugin.json")) else { continue };
        let manifest: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap();
        let field = |name: &str| manifest[name].as_str().unwrap().to_owned();
        let mut run = Run::of(&output().join(field("library")), &field("id"), &|_| String::new());
        let descriptor = run.descriptor();
        let told = unsafe { [descriptor.id, descriptor.version].map(|text| text.as_str().unwrap().to_owned()) };
        if told != [field("id"), field("version")] {
            wrong.push(format!("{} says it is {told:?}", field("id")));
        }
        let status = run.init();
        if run.exited.load(Ordering::Acquire) {
            wrong.push(format!("{} ended when started ({status:?}): {:?}", field("id"), run.log()));
        }
        loaded += 1;
    }
    println!("{loaded} plugins loaded");
    assert!(loaded > 100, "only {loaded} plugins found");
    assert!(wrong.is_empty(), "{wrong:#?}");
}
