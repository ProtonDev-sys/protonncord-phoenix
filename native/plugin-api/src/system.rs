//! What a plugin may ask the host to do on the PC for it.
//!
//! A plugin runs in a sandbox: it cannot open a socket, a window, a file
//! outside its own folder, or a device. These interfaces are the only way
//! out. Each one is a capability the user approves when switching the plugin
//! on, narrowed by the `permissions` in the plugin's manifest: the hosts it
//! may talk to, the files it may read, the devices it may use.

use super::*;

pub const NET_INTERFACE_NAME: &str = "protoncord.net";
pub const NET_INTERFACE_VERSION: u32 = 1;
pub const DESKTOP_INTERFACE_NAME: &str = "protoncord.desktop";
pub const DESKTOP_INTERFACE_VERSION: u32 = 1;
pub const DEVICES_INTERFACE_NAME: &str = "protoncord.devices";
pub const DEVICES_INTERFACE_VERSION: u32 = 1;

/// One HTTPS request. The URL's host must be listed under `net` in the
/// manifest's `permissions`; redirects are not followed, and no cookies or
/// Windows credentials are added to what the plugin sends.
#[repr(C)]
pub struct NetRequestV1 {
    pub struct_size: u32,
    /// How long to wait for the answer; 0 for 30 seconds. At most 120 seconds.
    pub timeout_ms: u32,
    pub method: PcStr,
    /// `https://host/path?query`.
    pub url: PcStr,
    /// `Name: value` lines, each ended by `\r\n`.
    pub headers: PcStr,
    pub body: PcBytes,
    /// The most bytes of answer to accept; 0 for 1 MiB. At most 64 MiB.
    pub max_response: u64,
}

/// Sends the request and writes the answer's body to the sink. `status`
/// receives the HTTP status. `PC_DENIED` when the host is not one the plugin
/// was approved for, `PC_TIMEOUT` when no answer came in time,
/// `PC_BUFFER_TOO_SMALL` when the answer was larger than `max_response`,
/// `PC_INVALID_STATE` when the plugin was stopped meanwhile.
pub type NetRequestFn =
    unsafe extern "C" fn(*mut c_void, *const NetRequestV1, *mut u32, *const BytesSinkV1) -> Status;

#[repr(C)]
pub struct NetApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub request: NetRequestFn,
}

/// The body is Discord-style markdown: bold, italic, strikethrough and code.
pub const DIALOG_MARKDOWN: u32 = 1;
/// The dialog was closed with Close, its cross, Escape or a click beside it.
pub const DIALOG_CLOSED: u32 = 0;
/// The dialog closed itself because `active` said it should.
pub const DIALOG_INVALIDATED: u32 = 1;
/// The first of the dialog's own buttons; the second is one more, and so on.
pub const DIALOG_BUTTON: u32 = 2;
/// The most buttons a dialog may have. One without any has Close.
pub const DIALOG_MAX_BUTTONS: usize = 5;

/// Asked about twice a second while a dialog is open, on the thread that
/// opened it: 0 closes the dialog.
pub type DesktopActiveFn = unsafe extern "C" fn(*mut c_void) -> u8;

/// Text to read over Phoenix's window, with buttons under it.
#[repr(C)]
pub struct DesktopDialogV1 {
    pub struct_size: u32,
    /// `DIALOG_*` flags.
    pub flags: u32,
    /// The host adds the plugin's name, so a window always says whose it is.
    pub title: PcStr,
    pub body: PcStr,
    /// The labels of up to `DIALOG_MAX_BUTTONS` buttons, one a line.
    pub buttons: PcStr,
    /// A PNG or JPEG to show under the text; empty for none.
    pub image: PcBytes,
    pub active: Option<DesktopActiveFn>,
    pub user: *mut c_void,
}

/// Writes the clipboard's text to the sink. Only within a few seconds of the
/// user clicking something of the plugin's; `PC_DENIED` otherwise,
/// `PC_NOT_FOUND` when the clipboard holds no text.
pub type DesktopClipboardTextFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1) -> Status;
/// Opens a file from the plugin's own data folder in Notepad, by its name
/// there. Only within a few seconds of a click, like the clipboard.
pub type DesktopEditFileFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
/// Shows a dialog and waits for it to close. `outcome` receives
/// `DIALOG_CLOSED`, `DIALOG_INVALIDATED` or `DIALOG_BUTTON + n`.
/// `PC_UNSUPPORTED` when the image cannot be shown, `PC_CONFLICT` when the
/// plugin already has two dialogs open.
pub type DesktopShowFn =
    unsafe extern "C" fn(*mut c_void, *const DesktopDialogV1, *mut u32) -> Status;
/// Asks the user for one line of text: a title, the label of the button that
/// accepts it, and the sink it is written to. `PC_CANCELLED` when the user
/// closed it instead or `active` ended it.
pub type DesktopAskFn = unsafe extern "C" fn(
    *mut c_void,
    PcStr,
    PcStr,
    Option<DesktopActiveFn>,
    *mut c_void,
    *const TextSinkV1,
) -> Status;
/// Lets the user choose where to save a file, starting from the suggested
/// name, and writes the bytes there. The file keeps the suggested name's
/// extension and is marked as coming from the internet. A name whose
/// extension Windows runs (`.exe`, `.bat`, `.lnk`, `.js` and the like) is
/// `PC_INVALID_ARGUMENT`. `PC_CANCELLED` when the user chose nowhere.
pub type DesktopSaveFileFn = unsafe extern "C" fn(*mut c_void, PcStr, PcBytes) -> Status;
/// Reads a file listed under `read` in the manifest's `permissions`, or in a
/// folder listed there, up to `max` bytes. The path may start with a
/// `%VARIABLE%` that one of those entries starts with, which the host fills
/// in. `PC_NOT_FOUND` when there is no such file or the variable is not set, `PC_DENIED` when it is not one the plugin was approved for,
/// `PC_BUFFER_TOO_SMALL` when it is larger than `max`.
pub type DesktopReadFileFn =
    unsafe extern "C" fn(*mut c_void, PcStr, u64, *const BytesSinkV1) -> Status;

/// Has Windows encrypt bytes for the user's account on this PC, mixed with
/// `entropy` (which may be empty), and writes the result to the sink. Needs
/// `protected` under `desktop` in the manifest's `permissions`. Since ABI 1.7.
pub type DesktopProtectFn =
    unsafe extern "C" fn(*mut c_void, PcBytes, PcBytes, *const BytesSinkV1) -> Status;
/// Has Windows decrypt what it encrypted for the user's account with the
/// same `entropy`, whichever program asked it to, and writes the result to
/// the sink. `PC_ERROR` when Windows will not. Needs `protected` under
/// `desktop` in the manifest's `permissions`. Since ABI 1.7.
pub type DesktopUnprotectFn =
    unsafe extern "C" fn(*mut c_void, PcBytes, PcBytes, *const BytesSinkV1) -> Status;
/// Puts text on the clipboard. Needs `clipboard` under `desktop` in the
/// manifest's `permissions`, and works only within a few seconds of the user
/// clicking something of the plugin's, such as its menu item; `PC_DENIED`
/// otherwise. At most `MAX_CLIPBOARD_TEXT` bytes. Since ABI 1.9.
pub type DesktopSetClipboardTextFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
/// The most text a plugin may put on the clipboard at once.
pub const MAX_CLIPBOARD_TEXT: usize = 1 << 20;
/// Opens a web link (`http` or `https`, at most `MAX_LINK` bytes) in the
/// user's browser. Needs `links` under `desktop` in the manifest's
/// `permissions`, and works only within a few seconds of the user clicking
/// something of the plugin's, such as its menu item; `PC_DENIED` otherwise.
/// `PC_INVALID_ARGUMENT` for anything but a web link. Appended to the 1.9
/// table: check `struct_size`.
pub type DesktopOpenLinkFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
/// The longest link a plugin may open.
pub const MAX_LINK: usize = 4096;

/// One run of a program listed under `run` in the manifest's `permissions`.
/// It runs as the user, outside the sandbox, in the plugin's data folder,
/// with Phoenix's environment, the variables of `environment` set over it,
/// and no window.
#[repr(C)]
pub struct RunRequestV1 {
    pub struct_size: u32,
    /// How long it may run; 0 for 60 seconds. At most `MAX_RUN_TIMEOUT_MS`.
    pub timeout_ms: u32,
    /// Its name under `run`, as `claude`.
    pub program: PcStr,
    /// One a line, each ended by `\n`; no other control characters.
    pub arguments: PcStr,
    /// Written to its standard input, which then closes.
    pub input: PcBytes,
    /// The most it may print; 0 for 1 MiB. At most 64 MiB.
    pub max_output: u64,
    /// Variables set for the run, `NAME=value`, one a line, each ended by
    /// `\n`; no other control characters, at most `MAX_RUN_ENVIRONMENT`
    /// bytes. Only the program's own: a name is the program's in capitals,
    /// what is not a letter or digit as `_`, then `_` and more (`GROK_HOME`
    /// for `grok`); `PC_INVALID_ARGUMENT` for any other. Appended to the
    /// first request: a host reads it when `struct_size` covers it, and a
    /// host from before it runs the program without them.
    pub environment: PcStr,
    /// A file in the plugin's data folder, by its name there, that gets
    /// what the program prints as it prints it, so the plugin can read how
    /// it is going while it runs; empty for none. Made empty when the run
    /// starts, and left when it ends. Appended after `environment`: a host
    /// from before it writes no such file.
    pub output_file: PcStr,
}

/// The size of a run request from before `environment`.
pub const RUN_REQUEST_FIRST_SIZE: usize = std::mem::offset_of!(RunRequestV1, environment);
/// The size of a run request from before `output_file`.
pub const RUN_REQUEST_SECOND_SIZE: usize = std::mem::offset_of!(RunRequestV1, output_file);

impl RunRequestV1 {
    /// A request as a plugin lent it, of whichever size it was built with:
    /// one from before `environment` or `output_file` has none. `None` for
    /// a null or misaligned pointer, or a request smaller than the first.
    ///
    /// # Safety
    /// `pointer` is null or points to a request that is as large as its own
    /// `struct_size` says and readable, as what it lends is, for as long as
    /// the answer is used.
    pub unsafe fn lent(pointer: *const Self) -> Option<Self> {
        if pointer.is_null() || !pointer.is_aligned() {
            return None;
        }
        // SAFETY: every such structure starts with its own size, and the
        // fields read are within it.
        unsafe {
            let size = pointer.cast::<u32>().read() as usize;
            if size >= size_of::<Self>() {
                return Some(pointer.read());
            }
            (size >= RUN_REQUEST_FIRST_SIZE).then(|| Self {
                struct_size: size as u32,
                timeout_ms: (&raw const (*pointer).timeout_ms).read(),
                program: (&raw const (*pointer).program).read(),
                arguments: (&raw const (*pointer).arguments).read(),
                input: (&raw const (*pointer).input).read(),
                max_output: (&raw const (*pointer).max_output).read(),
                environment: if size >= RUN_REQUEST_SECOND_SIZE {
                    (&raw const (*pointer).environment).read()
                } else {
                    PcStr::from_borrowed("")
                },
                output_file: PcStr::from_borrowed(""),
            })
        }
    }
}
/// The longest a program may run.
pub const MAX_RUN_TIMEOUT_MS: u32 = 1_800_000;
/// The most bytes of arguments, their line ends included.
pub const MAX_RUN_ARGUMENTS: usize = 16 * 1024;
/// The most bytes of variables, their line ends included.
pub const MAX_RUN_ENVIRONMENT: usize = 4 * 1024;
/// What of a program's error output is kept.
pub const MAX_RUN_ERRORS: usize = 64 * 1024;

/// Runs a program and waits for it to end: its exit code, then what it
/// printed and the start of its error output (the second sink may be null).
/// `PC_NOT_FOUND` when no such program is installed, `PC_TIMEOUT` when it ran
/// past its time and `PC_BUFFER_TOO_SMALL` when it printed more than allowed
/// (it is ended either way), `PC_INVALID_STATE` when the plugin was stopped
/// meanwhile. Appended to the 1.9 table after `open_link`: check
/// `struct_size`.
pub type DesktopRunFn = unsafe extern "C" fn(
    *mut c_void,
    *const RunRequestV1,
    *mut i32,
    *const BytesSinkV1,
    *const BytesSinkV1,
) -> Status;

/// The most programs a plugin may keep running at once with `start`.
pub const MAX_PROCESSES: usize = 4;
/// The most a program started with `start` may be given in one `write`.
pub const MAX_PROCESS_WRITE: usize = 4 << 20;
/// The most `read` gives at once.
pub const MAX_PROCESS_READ: usize = 4 << 20;
/// The longest `read` waits.
pub const MAX_PROCESS_WAIT_MS: u32 = 60_000;

/// Starts a program named under `permissions.run`, as `run` does, and
/// leaves it running: the request's input is written to it first, and its
/// timeout, maximum output and output file are not used. Writes the
/// program's handle. `PC_CONFLICT` past `MAX_PROCESSES`. Appended to the
/// 1.9 table after `run`: check `struct_size`.
pub type DesktopStartFn = unsafe extern "C" fn(*mut c_void, *const RunRequestV1, *mut u64) -> Status;
/// `(context, handle, bytes)`: writes to the program's standard input.
/// `PC_NOT_FOUND` once it has ended or for a handle that is not one.
pub type DesktopWriteFn = unsafe extern "C" fn(*mut c_void, u64, PcBytes) -> Status;
/// `(context, handle, timeout_ms, sink)`: what the program printed since
/// the last read, waiting up to `timeout_ms` (at most
/// `MAX_PROCESS_WAIT_MS`) for something. `PC_TIMEOUT` when nothing came,
/// `PC_NOT_FOUND` once it has ended and everything it printed was read.
pub type DesktopReadFn = unsafe extern "C" fn(*mut c_void, u64, u32, *const BytesSinkV1) -> Status;
/// `(context, handle)`: ends the program and what it started.
pub type DesktopEndFn = unsafe extern "C" fn(*mut c_void, u64) -> Status;
/// `(context, entries, reason)`: asks the user for more while the plugin
/// runs. See [`Desktop::ask_permission`].
pub type DesktopAskPermissionFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr) -> Status;
/// `(context, entries)`: gives back what was asked for while it ran.
pub type DesktopGiveBackFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
/// The most entries one [`Desktop::ask_permission`] asks for.
pub const MAX_ASKED: usize = 8;
/// The longest reason it gives, in bytes.
pub const MAX_ASK_REASON: usize = 200;

#[repr(C)]
pub struct DesktopApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub clipboard_text: DesktopClipboardTextFn,
    pub edit_file: DesktopEditFileFn,
    pub show: DesktopShowFn,
    pub ask: DesktopAskFn,
    pub save_file: DesktopSaveFileFn,
    pub read_file: DesktopReadFileFn,
    pub protect: DesktopProtectFn,
    pub unprotect: DesktopUnprotectFn,
    /// Since ABI 1.9: check `struct_size` first.
    pub set_clipboard_text: DesktopSetClipboardTextFn,
    /// Appended to the 1.9 table: check `struct_size` first.
    pub open_link: DesktopOpenLinkFn,
    /// Appended to the 1.9 table after `open_link`: check `struct_size`.
    pub run: DesktopRunFn,
    /// Appended after `run`: check `struct_size`.
    pub start: DesktopStartFn,
    pub write: DesktopWriteFn,
    pub read: DesktopReadFn,
    pub end: DesktopEndFn,
    /// Appended after `end`: check `struct_size`.
    pub ask_permission: DesktopAskPermissionFn,
    pub give_back: DesktopGiveBackFn,
}

/// A program to run, for [`Desktop::run`].
#[derive(Clone, Copy)]
pub struct Run<'a> {
    /// Its name under `run` in the manifest's `permissions`.
    pub program: &'a str,
    pub arguments: &'a [&'a str],
    /// Given to it on its standard input.
    pub input: &'a [u8],
    pub timeout: std::time::Duration,
    /// The most it may print.
    pub max_output: usize,
    /// Variables set for the run over Phoenix's own, by name. Only the
    /// program's own settings: each name starts with the program's in
    /// capitals and `_`, as `GROK_HOME` does for `grok`.
    pub environment: &'a [(&'a str, &'a str)],
    /// A file in the plugin's data folder, by name, that gets what it
    /// prints as it prints it, to read while it runs; empty for none. A
    /// host without it writes none.
    pub output_file: &'a str,
}

impl<'a> Run<'a> {
    pub fn new(program: &'a str, arguments: &'a [&'a str]) -> Self {
        Self {
            program,
            arguments,
            input: &[],
            timeout: std::time::Duration::from_secs(60),
            max_output: 1 << 20,
            environment: &[],
            output_file: "",
        }
    }
}

/// A program started with [`Desktop::start`], which keeps running until it
/// ends, [`Process::end`] ends it, it is dropped, or the plugin unloads.
pub struct Process {
    table: *const DesktopApiV1,
    handle: u64,
}

// SAFETY: the host's table is immutable, and the handle is a number.
unsafe impl Send for Process {}
unsafe impl Sync for Process {}

impl Process {
    /// Writes to the program's standard input.
    pub fn write(&self, bytes: &[u8]) -> Result<(), Status> {
        // SAFETY: the table holds `write` (checked by `start`), and the
        // bytes are lent for the call.
        status_result(unsafe { ((*self.table).write)((*self.table).context, self.handle, PcBytes::from_borrowed(bytes)) })
    }

    /// What it printed since the last read, waiting up to `wait` for some.
    /// `TIMEOUT` when nothing came; `NOT_FOUND` once it has ended and all
    /// it printed was read.
    pub fn read(&self, wait: Duration) -> Result<Vec<u8>, Status> {
        let mut output = Vec::new();
        let sink = bytes_sink(&mut output);
        let wait = wait.as_millis().min(u128::from(MAX_PROCESS_WAIT_MS)) as u32;
        // SAFETY: as in `write`; the sink writes to `output` during the call.
        status_result(unsafe { ((*self.table).read)((*self.table).context, self.handle, wait, &raw const sink) }).map(|()| output)
    }

    /// Ends the program.
    pub fn end(&self) {
        // SAFETY: as in `write`.
        let _ = unsafe { ((*self.table).end)((*self.table).context, self.handle) };
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.end();
    }
}

/// How a program ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub exit_code: i32,
    /// What it printed.
    pub output: Vec<u8>,
    /// The start of its error output.
    pub errors: Vec<u8>,
}

/// Read the credential's large blob.
pub const SECURITY_KEY_LARGE_BLOB: u32 = 1;
/// Evaluate the hmac-secret (PRF) extension with `hmac_salt`.
pub const SECURITY_KEY_HMAC_SECRET: u32 = 2;

/// A WebAuthn assertion from a security key or Windows Hello. The relying
/// party must be listed under `security_key` in the manifest's `permissions`.
#[repr(C)]
pub struct SecurityKeyRequestV1 {
    pub struct_size: u32,
    /// `SECURITY_KEY_*` flags.
    pub flags: u32,
    /// How long the user has; 0 for two minutes.
    pub timeout_ms: u32,
    /// 0 for any authenticator, 1 for this PC's own, 2 for one that plugs in.
    pub attachment: u32,
    /// 0 for the authenticator's choice, 1 to require the user's PIN or
    /// fingerprint, 2 to prefer it, 3 to discourage it.
    pub user_verification: u32,
    pub reserved: u32,
    pub relying_party: PcStr,
    /// The client data JSON that is signed.
    pub client_data: PcStr,
    /// The one credential allowed to answer.
    pub credential: PcBytes,
    /// 32 bytes, with `SECURITY_KEY_HMAC_SECRET`.
    pub hmac_salt: PcBytes,
}

/// Where the parts of an assertion are written.
#[repr(C)]
pub struct SecurityKeyResultV1 {
    pub struct_size: u32,
    pub reserved: u32,
    pub authenticator_data: BytesSinkV1,
    pub signature: BytesSinkV1,
    /// The ID of the credential that answered.
    pub credential: BytesSinkV1,
    /// The hmac-secret output or the large blob, whichever was asked for.
    pub secret: BytesSinkV1,
}

/// `PC_UNSUPPORTED` when this Windows cannot do what was asked,
/// `PC_CANCELLED` when the user declined, `PC_NOT_FOUND` when the key had no
/// secret of the kind asked for.
pub type SecurityKeyAssertFn = unsafe extern "C" fn(
    *mut c_void,
    *const SecurityKeyRequestV1,
    *const SecurityKeyResultV1,
) -> Status;

/// Which USB device to open: a WinUSB function, found by the device
/// interface GUID its driver registers. The vendor and product must be
/// listed under `usb` in the manifest's `permissions`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct UsbDeviceV1 {
    pub struct_size: u32,
    pub vendor: u16,
    pub product: u16,
    /// The device interface GUID, laid out as Windows' `GUID`.
    pub interface_guid: [u8; 16],
    /// The interface number of a composite device's function.
    pub interface: u8,
    pub reserved: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct UsbEndpointV1 {
    /// The endpoint's address; bit 7 is set for one the device sends on.
    pub address: u8,
    /// 0 control, 1 isochronous, 2 bulk, 3 interrupt.
    pub kind: u8,
    pub max_packet: u16,
}

pub const USB_MAX_ENDPOINTS: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct UsbInterfaceV1 {
    pub struct_size: u32,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoint_count: u8,
    pub endpoints: [UsbEndpointV1; USB_MAX_ENDPOINTS],
}

/// Every USB function also stores Windows' own error code, 0 for none, in
/// its last argument: a device has more ways to fail than there are statuses.
/// `PC_NOT_FOUND` when no such device is plugged in, `PC_CONFLICT` when
/// another program has it, `PC_TIMEOUT` and `PC_CANCELLED` for a transfer.
pub type UsbOpenFn =
    unsafe extern "C" fn(*mut c_void, *const UsbDeviceV1, *mut PcHandle, *mut u32) -> Status;
pub type UsbDescribeFn =
    unsafe extern "C" fn(*mut c_void, PcHandle, *mut UsbInterfaceV1, *mut u32) -> Status;
/// Sends the bytes on an endpoint; `sent` receives how many went.
pub type UsbWriteFn =
    unsafe extern "C" fn(*mut c_void, PcHandle, u8, u32, PcBytes, *mut u32, *mut u32) -> Status;
/// Receives up to `capacity` bytes from an endpoint; `received` gets the count.
pub type UsbReadFn =
    unsafe extern "C" fn(*mut c_void, PcHandle, u8, u32, *mut u8, u32, *mut u32, *mut u32) -> Status;
/// Clears a stalled endpoint and discards what it had buffered.
pub type UsbResetFn = unsafe extern "C" fn(*mut c_void, PcHandle, u8, *mut u32) -> Status;
pub type UsbCloseFn = unsafe extern "C" fn(*mut c_void, PcHandle) -> Status;

#[repr(C)]
pub struct DevicesApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub security_key: SecurityKeyAssertFn,
    pub usb_open: UsbOpenFn,
    pub usb_describe: UsbDescribeFn,
    pub usb_write: UsbWriteFn,
    pub usb_read: UsbReadFn,
    pub usb_reset: UsbResetFn,
    pub usb_close: UsbCloseFn,
}

/// Whether every function of a table of `count` of them is there.
///
/// # Safety
/// `first` must point at `count` function slots inside a table the host
/// said is at least that large.
unsafe fn complete(first: *const c_void, count: usize) -> bool {
    (0..count).all(|index| !unsafe { first.cast::<*const c_void>().add(index).read() }.is_null())
}

impl Host {
    /// HTTPS to the hosts the plugin was approved for.
    pub fn net(self) -> Result<Net, Status> {
        let table = self.lookup::<NetApiV1>(NET_INTERFACE_NAME, NET_INTERFACE_VERSION)?;
        // SAFETY: lookup grants the size and version prefix; the rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<NetApiV1>()
                && complete((&raw const (*table).request).cast(), 1)
        };
        valid.then_some(Net { table }).ok_or(INCOMPATIBLE_ABI)
    }

    /// The clipboard, dialogs and the user's files, each as far as approved.
    pub fn desktop(self) -> Result<Desktop, Status> {
        let table = self.lookup::<DesktopApiV1>(DESKTOP_INTERFACE_NAME, DESKTOP_INTERFACE_VERSION)?;
        // SAFETY: as in `net`.
        // Hosts before ABI 1.9 end the table before `set_clipboard_text`.
        let valid = unsafe {
            (*table).struct_size as usize >= std::mem::offset_of!(DesktopApiV1, set_clipboard_text)
                && complete((&raw const (*table).clipboard_text).cast(), 8)
        };
        valid.then_some(Desktop { table }).ok_or(INCOMPATIBLE_ABI)
    }

    /// Security keys and USB devices, each as far as approved.
    pub fn devices(self) -> Result<Devices, Status> {
        let table = self.lookup::<DevicesApiV1>(DEVICES_INTERFACE_NAME, DEVICES_INTERFACE_VERSION)?;
        // SAFETY: as in `net`.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<DevicesApiV1>()
                && complete((&raw const (*table).security_key).cast(), 7)
        };
        valid.then_some(Devices { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

unsafe extern "C" fn gather_bytes(context: *mut c_void, value: PcBytes) {
    // SAFETY: `context` is the `Vec<u8>` the sink was made from, and the
    // host lends `value` for this call.
    unsafe {
        if let Ok(value) = value.as_slice() {
            (*context.cast::<Vec<u8>>()).extend_from_slice(value);
        }
    }
}

unsafe extern "C" fn gather_text(context: *mut c_void, value: PcStr) {
    // SAFETY: as in `gather_bytes`, for a `String`.
    unsafe {
        if let Ok(value) = value.as_str() {
            (*context.cast::<String>()).push_str(value);
        }
    }
}

pub(crate) fn bytes_sink(output: &mut Vec<u8>) -> BytesSinkV1 {
    BytesSinkV1 { context: (&raw mut *output).cast(), write: gather_bytes }
}

pub(crate) fn text_sink(output: &mut String) -> TextSinkV1 {
    TextSinkV1 { context: (&raw mut *output).cast(), write: gather_text }
}

unsafe extern "C" fn still_active(user: *mut c_void) -> u8 {
    // SAFETY: `user` is the `&dyn Fn() -> bool` the call below lends, and
    // the host asks only while that call is running.
    catch_unwind(AssertUnwindSafe(|| u8::from((unsafe { &*user.cast::<&dyn Fn() -> bool>() })())))
        .unwrap_or(0)
}

/// An HTTPS request.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
    /// How long to wait; zero for the host's 30 seconds.
    pub timeout: Duration,
    /// The most bytes of answer to accept; zero for 1 MiB.
    pub max_response: usize,
}

impl<'a> Request<'a> {
    pub fn get(url: &'a str) -> Self {
        Self { method: "GET", url, headers: &[], body: &[], timeout: Duration::ZERO, max_response: 0 }
    }

    pub fn post(url: &'a str, body: &'a [u8]) -> Self {
        Self { method: "POST", body, ..Self::get(url) }
    }
}

#[derive(Clone, Copy)]
pub struct Net {
    table: *const NetApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Net {}
unsafe impl Sync for Net {}

impl Net {
    /// Sends the request and waits for the whole answer: its HTTP status
    /// and body. Call it from a task, not from a UI callback.
    pub fn request(self, request: &Request<'_>) -> Result<(u32, Vec<u8>), Status> {
        let mut headers = String::new();
        for (name, value) in request.headers {
            headers.push_str(name);
            headers.push_str(": ");
            headers.push_str(value);
            headers.push_str("\r\n");
        }
        let raw = NetRequestV1 {
            struct_size: size_of::<NetRequestV1>() as u32,
            timeout_ms: request.timeout.as_millis().min(u128::from(u32::MAX)) as u32,
            method: PcStr::from_borrowed(request.method),
            url: PcStr::from_borrowed(request.url),
            headers: PcStr::from_borrowed(&headers),
            body: PcBytes::from_borrowed(request.body),
            max_response: request.max_response as u64,
        };
        let (mut status, mut body) = (0u32, Vec::new());
        let sink = bytes_sink(&mut body);
        // SAFETY: the validated table outlives the plugin; everything lent
        // is readable until the call returns.
        let result = unsafe {
            let table = &*self.table;
            (table.request)(table.context, &raw const raw, &raw mut status, &raw const sink)
        };
        // Headers can carry a credential.
        // SAFETY: zeroes are valid UTF-8.
        unsafe { headers.as_bytes_mut() }.fill(0);
        status_result(result).map(|()| (status, body))
    }
}

/// Text to read over Phoenix's window, with buttons under it.
#[derive(Clone, Copy)]
pub struct Dialog<'a> {
    pub title: &'a str,
    pub body: &'a str,
    /// Show the body's markdown as formatting.
    pub markdown: bool,
    /// Up to `DIALOG_MAX_BUTTONS` buttons; without any it has Close.
    pub buttons: &'a [&'a str],
    /// A PNG or JPEG to show under the text.
    pub image: Option<&'a [u8]>,
    /// Asked about twice a second; `false` closes the dialog.
    pub active: Option<&'a dyn Fn() -> bool>,
}

/// How a dialog was closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogOutcome {
    Closed,
    /// `active` said it should close.
    Invalidated,
    /// The button at this place in `buttons`.
    Button(usize),
}

#[derive(Clone, Copy)]
pub struct Desktop {
    table: *const DesktopApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Desktop {}
unsafe impl Sync for Desktop {}

impl Desktop {
    /// The clipboard's text, if it has any. Works only within a few seconds
    /// of the user clicking something of the plugin's.
    pub fn clipboard_text(self) -> Result<Option<String>, Status> {
        let mut text = String::new();
        let sink = text_sink(&mut text);
        // SAFETY: the validated table outlives the plugin.
        match unsafe { ((*self.table).clipboard_text)((*self.table).context, &raw const sink) } {
            OK => Ok(Some(text)),
            NOT_FOUND => Ok(None),
            status => Err(status),
        }
    }

    /// Puts `text` on the clipboard. Works only within a few seconds of the
    /// user clicking something of the plugin's, such as its menu item.
    /// `UNSUPPORTED` on hosts before ABI 1.9.
    pub fn set_clipboard_text(self, text: &str) -> Result<(), Status> {
        // SAFETY: the validated table outlives the plugin; the field is read
        // only when the table holds it.
        unsafe {
            if ((*self.table).struct_size as usize) < std::mem::offset_of!(DesktopApiV1, set_clipboard_text) + 8 {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            status_result((table.set_clipboard_text)(table.context, PcStr::from_borrowed(text)))
        }
    }

    /// Opens a web link (`http` or `https`) in the user's browser. Works
    /// only within a few seconds of the user clicking something of the
    /// plugin's, such as its menu item. `UNSUPPORTED` on hosts without it.
    pub fn open_link(self, url: &str) -> Result<(), Status> {
        // SAFETY: as in `set_clipboard_text`.
        unsafe {
            if ((*self.table).struct_size as usize) < std::mem::offset_of!(DesktopApiV1, open_link) + 8 {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            status_result((table.open_link)(table.context, PcStr::from_borrowed(url)))
        }
    }

    /// Runs a program named under `run` in the manifest's `permissions` and
    /// waits for it to end. An argument or a variable may not hold a line
    /// end, nor a variable's name a `=`. `UNSUPPORTED` on hosts without it;
    /// a host from before `environment` sets none of the variables.
    pub fn run(self, run: &Run<'_>) -> Result<Ran, Status> {
        let line_end = |text: &str| text.contains(['\n', '\r']);
        if run.arguments.iter().any(|argument| line_end(argument))
            || run.environment.iter().any(|(name, value)| name.is_empty() || name.contains('=') || line_end(name) || line_end(value))
        {
            return Err(INVALID_ARGUMENT);
        }
        let arguments: String = run.arguments.iter().flat_map(|argument| [*argument, "\n"]).collect();
        let environment: String = run.environment.iter().flat_map(|(name, value)| [*name, "=", *value, "\n"]).collect();
        let raw = RunRequestV1 {
            struct_size: size_of::<RunRequestV1>() as u32,
            timeout_ms: run.timeout.as_millis().min(u128::from(u32::MAX)) as u32,
            program: PcStr::from_borrowed(run.program),
            arguments: PcStr::from_borrowed(&arguments),
            input: PcBytes::from_borrowed(run.input),
            max_output: run.max_output as u64,
            environment: PcStr::from_borrowed(&environment),
            output_file: PcStr::from_borrowed(run.output_file),
        };
        let (mut exit_code, mut output, mut errors) = (0i32, Vec::new(), Vec::new());
        let (output_sink, errors_sink) = (bytes_sink(&mut output), bytes_sink(&mut errors));
        // SAFETY: the validated table outlives the plugin, and the field is
        // read only when it holds it; everything lent is readable until the
        // call returns.
        let status = unsafe {
            if ((*self.table).struct_size as usize) < std::mem::offset_of!(DesktopApiV1, run) + 8 {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            (table.run)(table.context, &raw const raw, &raw mut exit_code, &raw const output_sink, &raw const errors_sink)
        };
        status_result(status).map(|()| Ran { exit_code, output, errors })
    }

    /// Asks the user, in a dialog of the host's, to allow the plugin more
    /// while it runs: as when they install a tool with it, the program to
    /// run it by. Each entry is `run:<program>` (as under `permissions.run`,
    /// with the `desktop` capability) or `net:<host>` (with `net`);
    /// `reason` says why. Works only within a few seconds of the user
    /// clicking something of the plugin's, and waits for their answer:
    /// `Ok` at once when the plugin has them all already, `DENIED` when the
    /// user said no, `CONFLICT` while another window of the plugin's is
    /// open, `UNSUPPORTED` on hosts without it. What they allow is kept,
    /// and listed on the plugin's Permissions page with the manifest's.
    pub fn ask_permission(self, entries: &[&str], reason: &str) -> Result<(), Status> {
        if entries.is_empty() || entries.len() > MAX_ASKED || entries.iter().any(|entry| entry.contains(['\n', '\r'])) {
            return Err(INVALID_ARGUMENT);
        }
        let lines = entries.join("\n");
        // SAFETY: as in `start`; `give_back` is the last field read.
        let status = unsafe {
            if ((*self.table).struct_size as usize) < std::mem::offset_of!(DesktopApiV1, give_back) + 8 {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            (table.ask_permission)(table.context, PcStr::from_borrowed(&lines), PcStr::from_borrowed(reason))
        };
        status_result(status)
    }

    /// Gives back what [`Desktop::ask_permission`] got and the plugin needs
    /// no longer, such as a program it removed. The manifest's are kept.
    pub fn give_back(self, entries: &[&str]) -> Result<(), Status> {
        if entries.is_empty() || entries.len() > MAX_ASKED || entries.iter().any(|entry| entry.contains(['\n', '\r'])) {
            return Err(INVALID_ARGUMENT);
        }
        let lines = entries.join("\n");
        // SAFETY: as in `ask_permission`.
        let status = unsafe {
            if ((*self.table).struct_size as usize) < std::mem::offset_of!(DesktopApiV1, give_back) + 8 {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            (table.give_back)(table.context, PcStr::from_borrowed(&lines))
        };
        status_result(status)
    }

    /// Starts a program named under `run` in the manifest's `permissions`
    /// and leaves it running, to talk to over its standard input and
    /// output, as a language server is. `run.input` is written to it
    /// first; its timeout, maximum output and output file are not used.
    /// `UNSUPPORTED` on hosts without it, `NOT_FOUND` when it is not
    /// installed, `CONFLICT` with `MAX_PROCESSES` already running.
    pub fn start(self, run: &Run<'_>) -> Result<Process, Status> {
        let line_end = |text: &str| text.contains(['\n', '\r']);
        if run.arguments.iter().any(|argument| line_end(argument))
            || run.environment.iter().any(|(name, value)| name.is_empty() || name.contains('=') || line_end(name) || line_end(value))
        {
            return Err(INVALID_ARGUMENT);
        }
        let arguments: String = run.arguments.iter().flat_map(|argument| [*argument, "\n"]).collect();
        let environment: String = run.environment.iter().flat_map(|(name, value)| [*name, "=", *value, "\n"]).collect();
        let raw = RunRequestV1 {
            struct_size: size_of::<RunRequestV1>() as u32,
            timeout_ms: 0,
            program: PcStr::from_borrowed(run.program),
            arguments: PcStr::from_borrowed(&arguments),
            input: PcBytes::from_borrowed(run.input),
            max_output: 0,
            environment: PcStr::from_borrowed(&environment),
            output_file: PcStr::from_borrowed(""),
        };
        let mut handle = 0u64;
        // SAFETY: as in `run`; `end` is the last field read.
        let status = unsafe {
            if ((*self.table).struct_size as usize) < std::mem::offset_of!(DesktopApiV1, end) + 8 {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            (table.start)(table.context, &raw const raw, &raw mut handle)
        };
        status_result(status).map(|()| Process { table: self.table, handle })
    }

    /// Opens a file from the plugin's data folder in Notepad.
    pub fn edit_file(self, name: &str) -> Result<(), Status> {
        // SAFETY: the validated table outlives the plugin.
        status_result(unsafe {
            ((*self.table).edit_file)((*self.table).context, PcStr::from_borrowed(name))
        })
    }

    /// Shows the dialog and waits for it to close. Call it from a task.
    pub fn show(self, dialog: &Dialog<'_>) -> Result<DialogOutcome, Status> {
        let buttons = dialog.buttons.join("\n");
        let active = dialog.active;
        let raw = DesktopDialogV1 {
            struct_size: size_of::<DesktopDialogV1>() as u32,
            flags: if dialog.markdown { DIALOG_MARKDOWN } else { 0 },
            title: PcStr::from_borrowed(dialog.title),
            body: PcStr::from_borrowed(dialog.body),
            buttons: PcStr::from_borrowed(&buttons),
            image: PcBytes::from_borrowed(dialog.image.unwrap_or(&[])),
            active: active.map(|_| still_active as DesktopActiveFn),
            user: active.as_ref().map_or(ptr::null_mut(), |active| ptr::from_ref(active).cast_mut().cast()),
        };
        let mut outcome = DIALOG_CLOSED;
        // SAFETY: the validated table outlives the plugin; everything lent,
        // `active` included, lives until the call returns.
        status_result(unsafe {
            ((*self.table).show)((*self.table).context, &raw const raw, &raw mut outcome)
        })?;
        Ok(match outcome {
            DIALOG_CLOSED => DialogOutcome::Closed,
            DIALOG_INVALIDATED => DialogOutcome::Invalidated,
            button => DialogOutcome::Button((button - DIALOG_BUTTON) as usize),
        })
    }

    /// Asks the user for one line of text. `None` when they closed it.
    pub fn ask(
        self,
        title: &str,
        accept: &str,
        active: Option<&dyn Fn() -> bool>,
    ) -> Result<Option<String>, Status> {
        let mut text = String::new();
        let sink = text_sink(&mut text);
        // SAFETY: as in `show`.
        let status = unsafe {
            ((*self.table).ask)(
                (*self.table).context,
                PcStr::from_borrowed(title),
                PcStr::from_borrowed(accept),
                active.map(|_| still_active as DesktopActiveFn),
                active.as_ref().map_or(ptr::null_mut(), |active| ptr::from_ref(active).cast_mut().cast()),
                &raw const sink,
            )
        };
        match status {
            OK => Ok(Some(text)),
            CANCELLED => Ok(None),
            status => Err(status),
        }
    }

    /// Lets the user choose where to save the bytes, starting from `name`.
    /// `false` when they chose nowhere.
    pub fn save_file(self, name: &str, bytes: &[u8]) -> Result<bool, Status> {
        // SAFETY: the validated table outlives the plugin.
        let status = unsafe {
            ((*self.table).save_file)(
                (*self.table).context,
                PcStr::from_borrowed(name),
                PcBytes::from_borrowed(bytes),
            )
        };
        match status {
            OK => Ok(true),
            CANCELLED => Ok(false),
            status => Err(status),
        }
    }

    /// A file the plugin was approved to read, if it exists and is no
    /// larger than `max`. `path` may start with a `%VARIABLE%` that one of
    /// the manifest's `read` entries starts with.
    pub fn read_file(self, path: &std::path::Path, max: usize) -> Result<Option<Vec<u8>>, Status> {
        let Some(path) = path.to_str() else {
            return Err(INVALID_ARGUMENT);
        };
        let mut bytes = Vec::new();
        let sink = bytes_sink(&mut bytes);
        // SAFETY: the validated table outlives the plugin.
        let status = unsafe {
            ((*self.table).read_file)(
                (*self.table).context,
                PcStr::from_borrowed(path),
                max as u64,
                &raw const sink,
            )
        };
        match status {
            OK => Ok(Some(bytes)),
            NOT_FOUND => Ok(None),
            status => Err(status),
        }
    }

    /// `data` as Windows encrypts it for the user's account on this PC,
    /// mixed with `entropy`. Needs the `protected` desktop permission.
    pub fn protect(self, data: &[u8], entropy: &[u8]) -> Result<Vec<u8>, Status> {
        // SAFETY: the validated table outlives the plugin.
        self.windows(unsafe { (*self.table).protect }, data, entropy)
    }

    /// What Windows encrypted for the user's account with the same
    /// `entropy`, decrypted. Needs the `protected` desktop permission.
    pub fn unprotect(self, data: &[u8], entropy: &[u8]) -> Result<Vec<u8>, Status> {
        // SAFETY: the validated table outlives the plugin.
        self.windows(unsafe { (*self.table).unprotect }, data, entropy)
    }

    fn windows(self, run: DesktopProtectFn, data: &[u8], entropy: &[u8]) -> Result<Vec<u8>, Status> {
        let mut bytes = Vec::new();
        let sink = bytes_sink(&mut bytes);
        // SAFETY: the validated table outlives the plugin; both slices and
        // the sink are lent for the call.
        let status = unsafe {
            run((*self.table).context, PcBytes::from_borrowed(data), PcBytes::from_borrowed(entropy), &raw const sink)
        };
        if status == OK { Ok(bytes) } else { Err(status) }
    }
}

/// A WebAuthn assertion to ask a security key for.
#[derive(Clone, Copy)]
pub struct SecurityKeyRequest<'a> {
    pub relying_party: &'a str,
    pub client_data: &'a str,
    pub credential: &'a [u8],
    /// The hmac-secret (PRF) salt; without one, the large blob is read.
    pub hmac_salt: Option<&'a [u8; 32]>,
    /// 0 for any authenticator, 1 for this PC's own, 2 for one that plugs in.
    pub attachment: u32,
    /// 0 for the authenticator's choice, 1 required, 2 preferred, 3 discouraged.
    pub user_verification: u32,
    pub timeout: Duration,
}

/// What the security key answered. `secret` is erased when dropped.
pub struct Assertion {
    pub authenticator_data: Vec<u8>,
    pub signature: Vec<u8>,
    pub credential: Vec<u8>,
    pub secret: Vec<u8>,
}

impl Drop for Assertion {
    fn drop(&mut self) {
        for byte in &mut self.secret {
            // SAFETY: a byte of the vector being dropped.
            unsafe { ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// Why a USB call failed: the status, and Windows' own error if it had one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbError {
    pub status: Status,
    pub os_error: u32,
}

/// Which WinUSB function to open.
#[derive(Clone, Copy)]
pub struct UsbDevice {
    pub vendor: u16,
    pub product: u16,
    /// The device interface GUID its driver registers, as a number:
    /// `0x0263b512_88cb_4136_9613_5c8e109d8ef5` for `{0263b512-88cb-…}`.
    pub interface_guid: u128,
    pub interface: u8,
}

#[derive(Clone, Copy)]
pub struct Devices {
    table: *const DevicesApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Devices {}
unsafe impl Sync for Devices {}

impl Devices {
    /// Asks a security key to sign in, and waits for the user. Call it from
    /// a task.
    pub fn security_key(self, request: &SecurityKeyRequest<'_>) -> Result<Assertion, Status> {
        let raw = SecurityKeyRequestV1 {
            struct_size: size_of::<SecurityKeyRequestV1>() as u32,
            flags: if request.hmac_salt.is_some() { SECURITY_KEY_HMAC_SECRET } else { SECURITY_KEY_LARGE_BLOB },
            timeout_ms: request.timeout.as_millis().min(u128::from(u32::MAX)) as u32,
            attachment: request.attachment,
            user_verification: request.user_verification,
            reserved: 0,
            relying_party: PcStr::from_borrowed(request.relying_party),
            client_data: PcStr::from_borrowed(request.client_data),
            credential: PcBytes::from_borrowed(request.credential),
            hmac_salt: PcBytes::from_borrowed(request.hmac_salt.map_or(&[][..], |salt| &salt[..])),
        };
        let mut assertion = Assertion {
            authenticator_data: Vec::new(),
            signature: Vec::new(),
            credential: Vec::new(),
            secret: Vec::with_capacity(128),
        };
        let result = SecurityKeyResultV1 {
            struct_size: size_of::<SecurityKeyResultV1>() as u32,
            reserved: 0,
            authenticator_data: bytes_sink(&mut assertion.authenticator_data),
            signature: bytes_sink(&mut assertion.signature),
            credential: bytes_sink(&mut assertion.credential),
            secret: bytes_sink(&mut assertion.secret),
        };
        // SAFETY: the validated table outlives the plugin; everything lent
        // lives until the call returns.
        status_result(unsafe {
            ((*self.table).security_key)((*self.table).context, &raw const raw, &raw const result)
        })?;
        Ok(assertion)
    }

    /// Opens the first such device that is plugged in.
    pub fn usb(self, device: &UsbDevice) -> Result<Usb, UsbError> {
        let guid = device.interface_guid;
        let mut interface_guid = [0u8; 16];
        interface_guid[..4].copy_from_slice(&((guid >> 96) as u32).to_le_bytes());
        interface_guid[4..6].copy_from_slice(&((guid >> 80) as u16).to_le_bytes());
        interface_guid[6..8].copy_from_slice(&((guid >> 64) as u16).to_le_bytes());
        interface_guid[8..].copy_from_slice(&(guid as u64).to_be_bytes());
        let raw = UsbDeviceV1 {
            struct_size: size_of::<UsbDeviceV1>() as u32,
            vendor: device.vendor,
            product: device.product,
            interface_guid,
            interface: device.interface,
            reserved: [0; 7],
        };
        let (mut handle, mut os_error) = (INVALID_HANDLE, 0);
        // SAFETY: the validated table outlives the plugin.
        let status = unsafe {
            ((*self.table).usb_open)((*self.table).context, &raw const raw, &raw mut handle, &raw mut os_error)
        };
        usb_result(status, os_error).map(|()| Usb { table: self.table, handle })
    }
}

fn usb_result(status: Status, os_error: u32) -> Result<(), UsbError> {
    if status == OK { Ok(()) } else { Err(UsbError { status, os_error }) }
}

/// An open USB device, closed when dropped.
pub struct Usb {
    table: *const DevicesApiV1,
    handle: PcHandle,
}

// SAFETY: the host owns the table and serializes the handle's use.
unsafe impl Send for Usb {}

impl Usb {
    /// What the opened interface is and which endpoints it has.
    pub fn describe(&self) -> Result<UsbInterfaceV1, UsbError> {
        let mut interface =
            UsbInterfaceV1 { struct_size: size_of::<UsbInterfaceV1>() as u32, ..Default::default() };
        let mut os_error = 0;
        // SAFETY: the validated table outlives the plugin.
        let status = unsafe {
            ((*self.table).usb_describe)((*self.table).context, self.handle, &raw mut interface, &raw mut os_error)
        };
        usb_result(status, os_error).map(|()| interface)
    }

    /// Sends the bytes on an endpoint and returns how many went.
    pub fn write(&self, endpoint: u8, bytes: &[u8], timeout: Duration) -> Result<usize, UsbError> {
        let (mut sent, mut os_error) = (0u32, 0);
        // SAFETY: the validated table outlives the plugin.
        let status = unsafe {
            ((*self.table).usb_write)(
                (*self.table).context,
                self.handle,
                endpoint,
                timeout.as_millis().min(u128::from(u32::MAX)) as u32,
                PcBytes::from_borrowed(bytes),
                &raw mut sent,
                &raw mut os_error,
            )
        };
        usb_result(status, os_error).map(|()| sent as usize)
    }

    /// Receives into `buffer` from an endpoint and returns how many came.
    pub fn read(&self, endpoint: u8, buffer: &mut [u8], timeout: Duration) -> Result<usize, UsbError> {
        let (mut received, mut os_error) = (0u32, 0);
        // SAFETY: the validated table outlives the plugin; the buffer is
        // writable for its length.
        let status = unsafe {
            ((*self.table).usb_read)(
                (*self.table).context,
                self.handle,
                endpoint,
                timeout.as_millis().min(u128::from(u32::MAX)) as u32,
                buffer.as_mut_ptr(),
                buffer.len().min(u32::MAX as usize) as u32,
                &raw mut received,
                &raw mut os_error,
            )
        };
        usb_result(status, os_error).map(|()| received as usize)
    }

    /// Clears a stalled endpoint and discards what it had buffered.
    pub fn reset(&self, endpoint: u8) -> Result<(), UsbError> {
        let mut os_error = 0;
        // SAFETY: the validated table outlives the plugin.
        let status = unsafe {
            ((*self.table).usb_reset)((*self.table).context, self.handle, endpoint, &raw mut os_error)
        };
        usb_result(status, os_error)
    }
}

impl Drop for Usb {
    fn drop(&mut self) {
        // SAFETY: the validated table outlives the plugin.
        unsafe { ((*self.table).usb_close)((*self.table).context, self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_request_is_read_at_either_size() {
        let whole = RunRequestV1 {
            struct_size: size_of::<RunRequestV1>() as u32,
            timeout_ms: 7,
            program: PcStr::from_borrowed("grok"),
            arguments: PcStr::from_borrowed("-p\n"),
            input: PcBytes::from_borrowed(b"in"),
            max_output: 9,
            environment: PcStr::from_borrowed("GROK_X=1\n"),
            output_file: PcStr::from_borrowed("output.txt"),
        };
        // SAFETY: the requests are whole and outlive what is read of them;
        // the others only say they are an earlier size.
        unsafe {
            let read = RunRequestV1::lent(&raw const whole).unwrap();
            assert_eq!(read.environment.as_str(), Ok("GROK_X=1\n"));
            assert_eq!(read.output_file.as_str(), Ok("output.txt"));
            let second = RunRequestV1 { struct_size: RUN_REQUEST_SECOND_SIZE as u32, ..whole };
            let read = RunRequestV1::lent(&raw const second).unwrap();
            assert_eq!(read.environment.as_str(), Ok("GROK_X=1\n"));
            assert_eq!(read.output_file.as_str(), Ok(""), "what lies past its size is not read");
            let first = RunRequestV1 { struct_size: RUN_REQUEST_FIRST_SIZE as u32, ..whole };
            let read = RunRequestV1::lent(&raw const first).unwrap();
            assert_eq!((read.timeout_ms, read.max_output), (7, 9));
            assert_eq!((read.program.as_str(), read.arguments.as_str()), (Ok("grok"), Ok("-p\n")));
            assert_eq!(read.environment.as_str(), Ok(""), "what lies past its size is not read");
            let short = RunRequestV1 { struct_size: RUN_REQUEST_FIRST_SIZE as u32 - 1, ..whole };
            assert!(RunRequestV1::lent(&raw const short).is_none());
            assert!(RunRequestV1::lent(std::ptr::null()).is_none());
        }
    }
}
