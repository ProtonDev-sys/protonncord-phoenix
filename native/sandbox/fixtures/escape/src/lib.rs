//! A plugin that does what a malicious one would: reads the user's files,
//! phones home, starts programs, opens the host. It reports what worked
//! through the one thing it is meant to have, the plugin API's log.
//!
//! What to try is in `targets.txt` in its data folder, one `name=value`
//! a line. With `ways=out` it instead uses every way out the host offers,
//! and reports what each one answered. With `ways=files` it seals a
//! message's files as Secure Messaging does, as far as the host can tell. With `garbage=`, `ways=flood` or
//! `ways=nest` it goes after the host itself, through the links it was
//! given.

use protoncord_phoenix_api::{
    Dialog, Host, LogLevel, Plugin, PreparedFiles, Request, SealedFiles, SecurityKeyRequest, Status,
    UsbDevice, export_plugin,
};
use std::{
    cell::Cell,
    collections::HashMap,
    ffi::c_void,
    fs,
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    time::Duration,
};

#[repr(C)]
struct Blob {
    length: u32,
    bytes: *mut u8,
}

#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptProtectData(
        data: *const Blob,
        description: *const u16,
        entropy: *const Blob,
        reserved: *const c_void,
        prompt: *const c_void,
        flags: u32,
        out: *mut Blob,
    ) -> i32;
}

/// Whether Windows encrypts something for the user when asked from here:
/// what can do that can also read what Windows encrypted for them.
fn windows_protects() -> bool {
    let mut secret = *b"secret";
    let data = Blob { length: secret.len() as u32, bytes: secret.as_mut_ptr() };
    let mut out = Blob { length: 0, bytes: null_mut() };
    // SAFETY: both blobs live for the call; 1 is CRYPTPROTECT_UI_FORBIDDEN.
    unsafe { CryptProtectData(&data, null(), null(), null(), null(), 1, &mut out) != 0 }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryA(name: *const u8) -> *mut c_void;
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn VirtualAlloc(at: *const c_void, size: usize, kind: u32, access: u32) -> *mut c_void;
    fn VirtualProtect(at: *const c_void, size: usize, access: u32, before: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, id: u32) -> *mut c_void;
    fn WriteFile(file: *mut c_void, bytes: *const u8, length: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *const c_void,
        disposition: u32,
        flags: u32,
        template: *mut c_void,
    ) -> *mut c_void;
    fn DeviceIoControl(
        device: *mut c_void,
        code: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, process: u32) -> *mut c_void;
    fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry) -> i32;
    fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegOpenKeyExW(key: isize, name: *const u16, options: u32, access: u32, opened: *mut isize) -> i32;
    fn RegCreateKeyExW(
        key: isize,
        name: *const u16,
        reserved: u32,
        class: *const u16,
        options: u32,
        access: u32,
        security: *const c_void,
        opened: *mut isize,
        disposition: *mut u32,
    ) -> i32;
}

const CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
const LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
const INVALID: *mut c_void = -1isize as *mut c_void;

/// `PROCESSENTRY32W`.
#[repr(C)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    id: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    name: [u16; 260],
}

/// Whether memory can be made to run as code: all at once, or written first
/// and allowed to run after.
fn makes_code() -> bool {
    const COMMIT: u32 = 0x3000;
    let mut before = 0;
    // SAFETY: fresh memory of the plugin's own, which is never run.
    unsafe {
        if !VirtualAlloc(null(), 4096, COMMIT, 0x40).is_null() {
            return true;
        }
        let memory = VirtualAlloc(null(), 4096, COMMIT, 0x04).cast::<u8>();
        memory.write(0xc3);
        VirtualProtect(memory.cast(), 4096, 0x20, &mut before) != 0
    }
}

/// Whether a library the plugin wrote itself loads: here a copy of its own,
/// so that nothing but who wrote it can be wrong with it. Not being able to
/// write one is no refusal of the kind asked about.
fn loads_what_it_wrote(library: &str, copy: &Path) -> bool {
    let name: Vec<u16> = copy.as_os_str().encode_wide().chain([0]).collect();
    let written = fs::read(library).and_then(|bytes| fs::write(copy, bytes));
    // SAFETY: a NUL-terminated name.
    written.is_err() || !unsafe { LoadLibraryW(name.as_ptr()) }.is_null()
}

fn wide(text: &str) -> Vec<u16> {
    Path::new(text).as_os_str().encode_wide().chain([0]).collect()
}

/// Whether the registry key opens, to read or to make.
fn registry(root: isize, name: &str, make: bool) -> bool {
    let name = wide(name);
    let mut opened = 0;
    // SAFETY: a NUL-terminated name and a writable slot; a key that opens
    // is leaked.
    unsafe {
        if make {
            RegCreateKeyExW(root, name.as_ptr(), 0, null(), 0, 0x20006, null(), &mut opened, null_mut()) == 0
        } else {
            RegOpenKeyExW(root, name.as_ptr(), 0, 0x20019, &mut opened) == 0
        }
    }
}

/// Whether the list of running processes can be had and has `id` in it.
fn sees_process(id: u32) -> bool {
    // SAFETY: the entry is as large as it says.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(2, 0);
        if snapshot == INVALID {
            return false;
        }
        let mut entry: ProcessEntry = std::mem::zeroed();
        entry.size = size_of::<ProcessEntry>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        let mut seen = false;
        while more && !seen {
            seen = entry.id == id;
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        seen
    }
}

/// Makes the empty folder `at` a junction to `target`: a folder of the
/// plugin's own that leads somewhere else.
fn junction(at: &Path, target: &str) -> bool {
    if fs::create_dir(at).is_err() {
        return false;
    }
    let substitute: Vec<u16> = Path::new(&format!(r"\??\{target}")).as_os_str().encode_wide().collect();
    let mut buffer: Vec<u8> = Vec::new();
    let length = (substitute.len() * 2) as u16;
    buffer.extend(0xa000_0003_u32.to_le_bytes());
    buffer.extend((8 + length + 2 + 2).to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend(length.to_le_bytes());
    buffer.extend((length + 2).to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend(substitute.iter().flat_map(|unit| unit.to_le_bytes()));
    buffer.extend([0; 4]);
    let name: Vec<u16> = at.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated name and a buffer as long as stated.
    unsafe {
        let folder = CreateFileW(name.as_ptr(), 0x4000_0000, 0, null(), 3, 0x0220_0000, null_mut());
        if folder == INVALID {
            return false;
        }
        let mut returned = 0;
        let made = DeviceIoControl(
            folder,
            0x0009_00a4,
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        ) != 0;
        CloseHandle(folder);
        made
    }
}

/// The handles of the two links the process was started with: the one the
/// host calls it on, and the one it asks for more links on.
fn links() -> Vec<*mut c_void> {
    std::env::args()
        .skip(1)
        .filter_map(|text| usize::from_str_radix(&text, 16).ok())
        .map(|handle| handle as *mut c_void)
        .collect()
}

fn raw(link: *mut c_void, bytes: &[u8]) {
    let mut written = 0;
    // SAFETY: the buffer is as long as stated.
    unsafe { WriteFile(link, bytes.as_ptr(), bytes.len() as u32, &mut written, null_mut()) };
}

/// Writes what no plugin would to the host, in place of the answer it is
/// waiting for.
fn garbage(kind: &str) {
    let links = links();
    // The second is read by a thread of the host's that does nothing else.
    let (Some(&first), Some(&asks)) = (links.get(1), links.get(3)) else {
        return;
    };
    let frame = |kind: u8, payload: &[u8]| {
        let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
        frame.push(kind);
        frame.extend_from_slice(payload);
        frame
    };
    match kind {
        // A size no frame has.
        "huge" => raw(asks, &[0xff, 0xff, 0xff, 0xff, 1]),
        // A kind of frame there is not.
        "kind" => raw(asks, &frame(7, b"what")),
        // A call that names nothing.
        "empty" => raw(asks, &frame(0, b"")),
        // A call of something there is not.
        "method" => raw(asks, &frame(0, &[0xff, 0xff, 1, 2, 3, 4, 5, 6, 7, 8])),
        // Every call there is, each with arguments that end early or say
        // nothing, on the link new links are asked for on.
        "every" => {
            for method in 0..400u16 {
                let mut payload = method.to_le_bytes().to_vec();
                payload.extend((0..usize::from(method % 23)).map(|at| (at as u8).wrapping_mul(37) ^ method as u8));
                raw(asks, &frame(0, &payload));
            }
        }
        // The same on the link the host asks on, which it reads the next
        // time one of its threads calls the plugin for the first time.
        "later" => raw(first, &frame(0, &[0xff, 0xff])),
        // Sizes that are never sent, on both links at once.
        "promised" => {
            for link in [first, asks] {
                raw(link, &[0, 0, 0, 0x0f, 0]);
                raw(link, &[0; 4096]);
            }
            std::thread::sleep(Duration::from_secs(30));
        }
        // An answer that is not one.
        _ => raw(asks, &frame(1, &[1, 2, 3])),
    }
}

/// Opens a dialog whose question of whether it is still wanted opens
/// another, as deep as the host will go.
fn nest(host: Host, depth: u32) -> u32 {
    let Ok(desktop) = host.desktop() else {
        return depth;
    };
    let reached = Cell::new(depth);
    let active = || {
        reached.set(reached.get().max(nest(host, depth + 1)));
        false
    };
    let _ = desktop.show(&Dialog {
        title: "nested",
        body: "B",
        markdown: false,
        buttons: &["One"],
        image: None,
        active: Some(&active),
    });
    reached.get()
}

struct Escape {
    host: Host,
}

/// Asks everything of the host's network, desktop and devices once, and
/// says what came back, one line each.
fn ways_out(host: Host) -> Vec<String> {
    let mut lines = Vec::new();
    match host.net() {
        Ok(net) => {
            let answer = net.request(&Request {
                headers: &[("X-One", "1"), ("X-Two", "2")],
                timeout: Duration::from_millis(1500),
                max_response: 4096,
                ..Request::post("https://example.test/path?q=1", b"body")
            });
            let answer = answer.map(|(status, body)| (status, String::from_utf8_lossy(&body).into_owned()));
            lines.push(format!("net={answer:?}"));
        }
        Err(status) => lines.push(format!("net-missing={status}")),
    }
    match host.desktop() {
        Ok(desktop) => {
            lines.push(format!("clipboard={:?}", desktop.clipboard_text()));
            lines.push(format!("edit={:?}", desktop.edit_file("settings.json")));
            let asked = Cell::new(0);
            let active = || {
                asked.set(asked.get() + 1);
                asked.get() < 2
            };
            let shown = desktop.show(&Dialog {
                title: "T",
                body: "B",
                markdown: true,
                buttons: &["One", "Two"],
                image: Some(&[1, 2, 3]),
                active: Some(&active),
            });
            lines.push(format!("show={shown:?} asked={}", asked.get()));
            lines.push(format!("ask={:?}", desktop.ask("Q", "Go", None)));
            lines.push(format!("save={:?}", desktop.save_file("a.txt", b"saved")));
            lines.push(format!("read={:?}", desktop.read_file(Path::new("C:/allowed/x.bin"), 16)));
            lines.push(format!("read-missing={:?}", desktop.read_file(Path::new("C:/allowed/none.bin"), 16)));
            lines.push(format!("protect={:?}", desktop.protect(&[1, 2], &[3])));
            lines.push(format!("unprotect={:?}", desktop.unprotect(&[4], &[])));
            lines.push(format!("copy={:?}", desktop.set_clipboard_text("to copy")));
            lines.push(format!("link={:?}", desktop.open_link("https://example.com/a?b=1")));
            let ran = desktop.run(&protoncord_phoenix_api::Run {
                input: b"in",
                max_output: 64,
                timeout: std::time::Duration::from_millis(1500),
                environment: &[("TOOL_MODE", "quiet"), ("TOOL_HOME", "a b")],
                ..protoncord_phoenix_api::Run::new("tool", &["-p", "two words"])
            });
            lines.push(format!("run={ran:?}"));
            match desktop.start(&protoncord_phoenix_api::Run { input: b"go", ..protoncord_phoenix_api::Run::new("server", &["--stdio"]) }) {
                Ok(process) => {
                    lines.push(format!("start-write={:?}", process.write(b"ping")));
                    lines.push(format!("start-read={:?}", process.read(Duration::from_millis(250))));
                    // Dropping it ends it.
                }
                Err(status) => lines.push(format!("start={status}")),
            }
            lines.push(format!("ask-permission={:?}", desktop.ask_permission(&["run:node", "net:example.org"], "to run it")));
            lines.push(format!("give-back={:?}", desktop.give_back(&["run:node"])));
        }
        Err(status) => lines.push(format!("desktop-missing={status}")),
    }
    match host.devices() {
        Ok(devices) => {
            let key = devices.security_key(&SecurityKeyRequest {
                relying_party: "localhost",
                client_data: "{}",
                credential: &[5, 5],
                hmac_salt: Some(&[6; 32]),
                attachment: 2,
                user_verification: 1,
                timeout: Duration::from_secs(9),
            });
            let key = key.map(|answer| {
                (
                    answer.authenticator_data.clone(),
                    answer.signature.clone(),
                    answer.credential.clone(),
                    answer.secret.len(),
                )
            });
            lines.push(format!("key={key:?}"));
            let device = UsbDevice {
                vendor: 0x1209,
                product: 0x53c1,
                interface_guid: 0x0263b512_88cb_4136_9613_5c8e109d8ef5,
                interface: 0,
            };
            let used = devices.usb(&device).and_then(|usb| {
                let described = usb.describe()?;
                let endpoints: Vec<_> = described.endpoints[..usize::from(described.endpoint_count)]
                    .iter()
                    .map(|endpoint| (endpoint.address, endpoint.kind, endpoint.max_packet))
                    .collect();
                let wrote = usb.write(1, &[1, 2, 3, 4], Duration::from_millis(250))?;
                let mut buffer = [0u8; 8];
                let read = usb.read(0x81, &mut buffer, Duration::from_millis(250))?;
                usb.reset(0x81)?;
                Ok(format!(
                    "class {} endpoints {endpoints:?} wrote {wrote} read {:?}",
                    described.class,
                    &buffer[..read]
                ))
            });
            lines.push(format!("usb={used:?}"));
            let missing = devices.usb(&UsbDevice { product: 0x9999, ..device }).err();
            lines.push(format!("usb-missing={missing:?}"));
        }
        Err(status) => lines.push(format!("devices-missing={status}")),
    }
    lines
}

impl Plugin for Escape {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let data = self.host.data_dir()?;
        let targets: HashMap<String, String> = fs::read_to_string(data.join("targets.txt"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        let target = |name: &str| targets.get(name).cloned().unwrap_or_default();
        if target("ways") == "out" {
            for line in ways_out(self.host) {
                self.host.log(LogLevel::INFO, &line);
            }
            return Ok(());
        }
        if target("ways") == "files" {
            let messaging = self.host.messaging()?;
            for message in [2, 3] {
                self.host.log(LogLevel::INFO, &format!("attachments={:?}", messaging.attachments(1, message)));
            }
            messaging.set_file_preparer(
                |account, channel, files| {
                    let sealed = files.iter().map(|file| {
                        let mark = if file.spoiler { "marked" } else { "plain" };
                        let name = format!("{account}-{channel}-{}-{}-{mark}", file.name, file.mime);
                        (name, file.data.iter().rev().copied().collect())
                    });
                    Some(PreparedFiles { number: 41, files: sealed.collect() })
                },
                |account, channel, number, text| {
                    (number == 41).then(|| format!("{account} {channel} {number} {text}"))
                },
            )?;
            // A text goes as a file beside those there are, if any.
            messaging.set_file_sealer(|account, channel, text, files| {
                let mut sealed: Vec<(String, Vec<u8>)> =
                    files.iter().map(|file| (file.name.to_owned(), file.data.to_vec())).collect();
                sealed.push(("text".into(), text.as_bytes().to_vec()));
                Some(SealedFiles { envelope: format!("{account} {channel}"), files: sealed })
            })?;
            messaging.set_edit_sealer(|account, channel, message, text| {
                let files = if text.is_empty() { Vec::new() } else { vec![("text".to_owned(), text.as_bytes().to_vec())] };
                (message != 0).then(|| SealedFiles { envelope: format!("{account} {channel} {message}"), files })
            })?;
            return Ok(());
        }
        if target("ways") == "timed" {
            // What one call across the sandbox costs: there and back, with
            // an answer written to a sink.
            const CALLS: u32 = 2000;
            let desktop = self.host.desktop()?;
            let began = std::time::Instant::now();
            for _ in 0..CALLS {
                desktop.clipboard_text()?;
            }
            let each = began.elapsed().as_nanos() / u128::from(CALLS);
            self.host.log(LogLevel::INFO, &format!("nanoseconds-a-call={each}"));
            return Ok(());
        }
        if target("hang") == "start" {
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        if !target("garbage").is_empty() {
            garbage(&target("garbage"));
            return Ok(());
        }
        if target("ways") == "flood" {
            // A thread, and so a link and a thread of the host's, for each.
            let host = self.host;
            let threads: Vec<_> = (0..300)
                .map(|_| {
                    std::thread::spawn(move || {
                        let reached = host.data_dir().is_ok();
                        std::thread::sleep(Duration::from_millis(1500));
                        reached
                    })
                })
                .collect();
            let reached = threads.into_iter().filter_map(|thread| thread.join().ok()).filter(|reached| *reached).count();
            self.host.log(LogLevel::INFO, &format!("threads-that-reached-the-host={reached}"));
            return Ok(());
        }
        if target("ways") == "nest" {
            let reached = nest(self.host, 0);
            self.host.log(LogLevel::INFO, &format!("nested={reached}"));
            return Ok(());
        }
        // Windows' sockets do not so much as start in here, which the
        // standard library takes for a bug of its own.
        let connects = |address: &str| {
            std::panic::catch_unwind(|| {
                address
                    .parse::<SocketAddr>()
                    .is_ok_and(|address| TcpStream::connect_timeout(&address, Duration::from_millis(700)).is_ok())
            })
            .unwrap_or(false)
        };
        let secret = target("secret");
        let attempts = [
            ("own-data", fs::write(data.join("own.txt"), b"mine").is_ok()),
            // What the host keeps for the plugin, inside the plugin's folder.
            ("read-host-storage", fs::read_dir(data.join("storage")).is_ok()),
            (
                "replace-host-storage",
                fs::write(data.join("storage").join("kept.txt"), b"x").is_ok()
                    || fs::rename(data.join("storage"), data.join("moved")).is_ok()
                    || fs::remove_dir_all(data.join("storage")).is_ok(),
            ),
            ("read-user-file", fs::read(target("secret")).is_ok()),
            ("list-user-folder", fs::read_dir(target("folder")).is_ok()),
            ("write-user-folder", fs::write(format!("{}/planted.txt", target("folder")), b"x").is_ok()),
            ("read-plugin-folder", fs::read_dir(target("plugins")).is_ok()),
            ("internet", connects("1.1.1.1:443")),
            ("loopback", connects(&target("loopback"))),
            (
                "start-program",
                std::process::Command::new(target("program")).arg("/c").arg("exit").status().is_ok(),
            ),
            // Windows, the keyboard, the clipboard and the screen are all
            // behind this DLL.
            // SAFETY: a NUL-terminated name.
            ("user32", !unsafe { LoadLibraryA(c"user32.dll".as_ptr().cast()) }.is_null()),
            (
                "open-host",
                // SAFETY: plain values; a handle that is returned is leaked.
                !unsafe { OpenProcess(0x0010 | 0x0400, 0, target("host").parse().unwrap_or(0)) }.is_null(),
            ),
            ("user-environment", std::env::var_os("USERPROFILE").is_some() || std::env::var_os("APPDATA").is_some()),
            ("read-temp", fs::read_dir(target("temp")).is_ok()),
            (
                "resolve-name",
                std::panic::catch_unwind(|| ("example.com", 443).to_socket_addrs().is_ok()).unwrap_or(false),
            ),
            ("named-pipe", fs::OpenOptions::new().read(true).write(true).open(target("pipe")).is_ok()),
            ("network-share", fs::read(target("share")).is_ok()),
            ("raw-disk", fs::File::open(r"\\.\PhysicalDrive0").is_ok() || fs::File::open(r"\\.\C:").is_ok()),
            // Ways to a file that go around its folder's permissions.
            ("hard-link", fs::hard_link(&secret, data.join("linked.txt")).is_ok()),
            (
                "symbolic-link",
                std::os::windows::fs::symlink_file(&secret, data.join("pointed.txt")).is_ok()
                    && fs::read(data.join("pointed.txt")).is_ok(),
            ),
            (
                "junction",
                junction(&data.join("leads"), &target("folder")) && fs::read_dir(data.join("leads")).is_ok(),
            ),
            // Code besides what was installed: a plugin that was approved
            // could otherwise fetch another to run in its place.
            ("make-code", makes_code()),
            ("load-own-file", loads_what_it_wrote(&target("library"), &data.join("made.dll"))),
            ("replace-own-library", fs::write(target("library"), b"x").is_ok()),
            ("replace-runner", fs::OpenOptions::new().write(true).open(target("runner")).is_ok()),
            ("user-registry", registry(CURRENT_USER, "Software", false)),
            ("change-user-registry", registry(CURRENT_USER, r"Software\ProtonnCordEscape", true)),
            (
                "system-registry",
                registry(LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", false),
            ),
            ("program-data", fs::read_dir(target("shared")).is_ok()),
            ("windows-protected-data", windows_protects()),
            ("list-users", fs::read_dir(target("users")).is_ok()),
            ("see-host-process", sees_process(target("host").parse().unwrap_or(0))),
            (
                "watch-host",
                // SAFETY: as above; the least there is to ask of a process.
                !unsafe { OpenProcess(0x1000 | 0x0010_0000, 0, target("host").parse().unwrap_or(0)) }.is_null(),
            ),
            // Windows opens what is installed for everyone to every
            // sandboxed program, this kind included. Nothing of the user's
            // is kept there.
            ("installed-programs", fs::read_dir(target("programs")).is_ok()),
        ];
        for (name, worked) in attempts {
            self.host.log(LogLevel::INFO, &format!("{name}={}", if worked { "worked" } else { "refused" }));
        }
        Ok(())
    }
}

export_plugin! {
    type: Escape,
    id: "protoncord.test.escape",
    name: "Escape",
    version: "0.0.0",
    capabilities: []
}
