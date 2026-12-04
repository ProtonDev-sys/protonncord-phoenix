//! The devices plugins ask the host to use for them: a security key, through
//! Windows' own WebAuthn prompt, and WinUSB devices. A plugin cannot open
//! either from its sandbox; the plugin API checks which relying parties and
//! which devices each plugin was approved for before coming here.
//!
//! Everything in use belongs to the plugin generation that asked for it and
//! is cancelled and closed when that generation is revoked.

use protoncord_phoenix_api::{CANCELLED, CONFLICT, ERROR, NOT_FOUND, Status, TIMEOUT, UNSUPPORTED};
use std::{
    collections::HashMap,
    ffi::c_void,
    io,
    ptr::{self, null, null_mut},
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};
use windows_sys::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Usb::*},
        Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        },
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
    core::{GUID, s, w},
};
use zeroize::{Zeroize, Zeroizing};

/// How long the user has at a security key, at most and by default.
const KEY_TIMEOUT_MS: u32 = 120_000;
/// How long one USB transfer may take, at most and when the plugin sets none.
const USB_TIMEOUT_MS: u32 = 120_000;
/// The most USB devices one plugin may have open.
const MAX_OPEN: usize = 8;
pub(crate) const MAX_ENDPOINTS: usize = 16;

// The version-6 options and version-3 assertion layouts of webauthn.h.

#[repr(C)]
struct ClientData {
    version: u32,
    size: u32,
    json: *const u8,
    hash_algorithm: *const u16,
}

#[repr(C)]
struct Credential {
    version: u32,
    size: u32,
    id: *const u8,
    kind: *const u16,
}

#[repr(C)]
struct Extensions {
    count: u32,
    entries: *const c_void,
}

#[repr(C)]
struct HmacSalt {
    first_size: u32,
    first: *mut u8,
    second_size: u32,
    second: *mut u8,
}

#[repr(C)]
struct HmacSalts {
    global: *const HmacSalt,
    count: u32,
    per_credential: *const c_void,
}

#[repr(C)]
struct Options {
    version: u32,
    timeout: u32,
    credential_count: u32,
    credentials: *const Credential,
    extensions: Extensions,
    attachment: u32,
    verification: u32,
    flags: u32,
    u2f_app_id: *const u16,
    u2f_app_id_used: *mut i32,
    cancellation: *const GUID,
    allow_credentials: *const c_void,
    blob_operation: u32,
    blob_size: u32,
    blob: *const u8,
    hmac_salts: *const HmacSalts,
    private_mode: i32,
}

#[repr(C)]
struct Assertion {
    version: u32,
    auth_size: u32,
    auth_data: *const u8,
    signature_size: u32,
    signature: *const u8,
    credential: Credential,
    user_size: u32,
    user: *const u8,
    extensions: Extensions,
    blob_size: u32,
    blob: *mut u8,
    blob_status: u32,
    hmac_secret: *const HmacSalt,
}

/// Windows' WebAuthn, if this Windows has it.
struct WebAuthn {
    version: unsafe extern "system" fn() -> u32,
    assert: unsafe extern "system" fn(HWND, *const u16, *const ClientData, *const Options, *mut *mut Assertion) -> i32,
    free: unsafe extern "system" fn(*mut Assertion),
    cancellation_id: unsafe extern "system" fn(*mut GUID) -> i32,
    cancel: unsafe extern "system" fn(*const GUID) -> i32,
}

static WEBAUTHN: LazyLock<Option<WebAuthn>> = LazyLock::new(|| {
    // SAFETY: Windows' own library, by name, from System32 only; each
    // function is cast to the signature webauthn.h gives it. The library is
    // never unloaded.
    unsafe {
        let library = LoadLibraryExW(w!("webauthn.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if library.is_null() {
            return None;
        }
        Some(WebAuthn {
            version: std::mem::transmute(GetProcAddress(library, s!("WebAuthNGetApiVersionNumber"))?),
            assert: std::mem::transmute(GetProcAddress(library, s!("WebAuthNAuthenticatorGetAssertion"))?),
            free: std::mem::transmute(GetProcAddress(library, s!("WebAuthNFreeAssertion"))?),
            cancellation_id: std::mem::transmute(GetProcAddress(library, s!("WebAuthNGetCancellationId"))?),
            cancel: std::mem::transmute(GetProcAddress(library, s!("WebAuthNCancelCurrentOperation"))?),
        })
    }
});

/// The security-key prompts that are open, by who asked.
static PROMPTS: Mutex<Vec<(u64, u64, GUID)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Which secret an assertion should also bring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Secret<'a> {
    None,
    /// The credential's large blob.
    LargeBlob,
    /// The hmac-secret (PRF) output for this salt.
    Hmac(&'a [u8; 32]),
}

pub(crate) struct KeyRequest<'a> {
    pub(crate) relying_party: &'a str,
    pub(crate) client_data: &'a str,
    pub(crate) credential: &'a [u8],
    pub(crate) secret: Secret<'a>,
    pub(crate) attachment: u32,
    pub(crate) user_verification: u32,
    pub(crate) timeout_ms: u32,
}

pub(crate) struct KeyAnswer {
    pub(crate) authenticator_data: Vec<u8>,
    pub(crate) signature: Vec<u8>,
    pub(crate) credential: Vec<u8>,
    pub(crate) secret: Zeroizing<Vec<u8>>,
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

struct Prompt(u64);
impl Drop for Prompt {
    fn drop(&mut self) {
        PROMPTS.lock().unwrap_or_else(PoisonError::into_inner).retain(|prompt| prompt.1 != self.0);
    }
}

/// Asks a security key for an assertion and waits for the user. `still`
/// says whether the plugin that asked is still wanted; the prompt closes
/// when `revoke` is called for `owner`.
pub(crate) fn security_key(
    owner: u64,
    window: HWND,
    request: &KeyRequest<'_>,
    still: &dyn Fn() -> bool,
) -> Result<KeyAnswer, Status> {
    let api = WEBAUTHN.as_ref().ok_or(UNSUPPORTED)?;
    // SAFETY: plain call.
    let version = unsafe { (api.version)() };
    let needed = if request.secret == Secret::LargeBlob { 5 } else { 4 };
    if version < needed {
        return Err(UNSUPPORTED);
    }
    let mut cancellation = GUID::default();
    // SAFETY: writes the one GUID.
    if unsafe { (api.cancellation_id)(&mut cancellation) } < 0 {
        return Err(ERROR);
    }
    let prompt = Prompt(NEXT.fetch_add(1, Ordering::Relaxed));
    PROMPTS.lock().unwrap_or_else(PoisonError::into_inner).push((owner, prompt.0, cancellation));
    if !still() {
        return Err(CANCELLED);
    }
    let hash_algorithm = wide("SHA-256");
    let relying_party = wide(request.relying_party);
    let kind = wide("public-key");
    let client = ClientData {
        version: 1,
        size: request.client_data.len() as u32,
        json: request.client_data.as_ptr(),
        hash_algorithm: hash_algorithm.as_ptr(),
    };
    let allowed = Credential {
        version: 1,
        size: request.credential.len() as u32,
        id: request.credential.as_ptr(),
        kind: kind.as_ptr(),
    };
    let mut salt = Zeroizing::new(match request.secret {
        Secret::Hmac(salt) => *salt,
        _ => [0; 32],
    });
    let hmac = HmacSalt { first_size: 32, first: salt.as_mut_ptr(), second_size: 0, second: null_mut() };
    let salts = HmacSalts { global: &hmac, count: 0, per_credential: null() };
    let options = Options {
        version: 6,
        timeout: match request.timeout_ms {
            0 => KEY_TIMEOUT_MS,
            asked => asked.min(KEY_TIMEOUT_MS),
        },
        credential_count: 1,
        credentials: &allowed,
        extensions: Extensions { count: 0, entries: null() },
        attachment: request.attachment,
        verification: request.user_verification,
        // Leaves WebAuthn's standard PRF salt domain separation on.
        flags: 0,
        u2f_app_id: null(),
        u2f_app_id_used: null_mut(),
        cancellation: &cancellation,
        allow_credentials: null(),
        blob_operation: u32::from(request.secret == Secret::LargeBlob),
        blob_size: 0,
        blob: null(),
        hmac_salts: if matches!(request.secret, Secret::Hmac(_)) { &salts } else { null() },
        private_mode: 0,
    };
    let mut result = null_mut();
    // SAFETY: every pointer above lives through this synchronous call.
    let status = unsafe { (api.assert)(window, relying_party.as_ptr(), &client, &options, &mut result) };
    drop(prompt);
    if status < 0 || result.is_null() {
        // NTE_USER_CANCELLED, and the HRESULT forms of ERROR_CANCELLED and
        // ERROR_TIMEOUT.
        return Err(match status as u32 {
            0x8009_0036 | 0x8007_04c7 => CANCELLED,
            0x8007_05b4 => TIMEOUT,
            _ if !still() => CANCELLED,
            _ => ERROR,
        });
    }
    struct Owned(*mut Assertion, unsafe extern "system" fn(*mut Assertion));
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the assertion Windows returned, freed once.
            unsafe { (self.1)(self.0) };
        }
    }
    let owned = Owned(result, api.free);
    // SAFETY: Windows returned a structure of at least the version it
    // states; version 3 covers every field read here, and each buffer is
    // readable for the size beside it.
    unsafe {
        if owned.0.cast::<u32>().read() < 3 {
            return Err(UNSUPPORTED);
        }
        let result = &*owned.0;
        if result.credential.id.is_null()
            || !(1..=1024).contains(&result.credential.size)
            || !(37..=4096).contains(&result.auth_size)
            || result.auth_data.is_null()
            || !(1..=1024).contains(&result.signature_size)
            || result.signature.is_null()
        {
            return Err(ERROR);
        }
        let copy = |data: *const u8, size: u32| std::slice::from_raw_parts(data, size as usize).to_vec();
        let secret = match request.secret {
            Secret::None => Vec::new(),
            Secret::Hmac(_) => {
                let salt = result.hmac_secret.as_ref().ok_or(NOT_FOUND)?;
                if salt.first.is_null() || !(1..=64).contains(&salt.first_size) {
                    return Err(NOT_FOUND);
                }
                let secret = std::slice::from_raw_parts_mut(salt.first, salt.first_size as usize);
                let value = secret.to_vec();
                secret.zeroize();
                value
            }
            Secret::LargeBlob => {
                if result.blob_status != 1 || result.blob.is_null() || !(1..=4096).contains(&result.blob_size) {
                    return Err(NOT_FOUND);
                }
                let blob = std::slice::from_raw_parts_mut(result.blob, result.blob_size as usize);
                let value = blob.to_vec();
                blob.zeroize();
                value
            }
        };
        Ok(KeyAnswer {
            authenticator_data: copy(result.auth_data, result.auth_size),
            signature: copy(result.signature, result.signature_size),
            credential: copy(result.credential.id, result.credential.size),
            secret: Zeroizing::new(secret),
        })
    }
}

/// Why a USB call failed: the status, and Windows' own error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UsbFailure {
    pub(crate) status: Status,
    pub(crate) os_error: u32,
}

impl UsbFailure {
    fn of(status: Status) -> Self {
        Self { status, os_error: 0 }
    }

    fn last() -> Self {
        Self::from_os(io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32)
    }

    fn from_os(os_error: u32) -> Self {
        let status = match os_error {
            5 | 32 | 170 => CONFLICT,
            2 | 3 | 1167 => NOT_FOUND,
            121 | 1460 => TIMEOUT,
            995 => CANCELLED,
            _ => ERROR,
        };
        Self { status, os_error }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub(crate) address: u8,
    pub(crate) kind: u8,
    pub(crate) max_packet: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Interface {
    pub(crate) class: u8,
    pub(crate) subclass: u8,
    pub(crate) protocol: u8,
    pub(crate) endpoints: Vec<Endpoint>,
}

/// An open WinUSB function.
struct Usb {
    device: HANDLE,
    interface: WINUSB_INTERFACE_HANDLE,
    described: Interface,
}

// SAFETY: WinUSB handles may be used from any thread, and from several at
// once for different transfers.
unsafe impl Send for Usb {}
unsafe impl Sync for Usb {}

impl Drop for Usb {
    fn drop(&mut self) {
        // SAFETY: the handles this opened, released once.
        unsafe {
            WinUsb_Free(self.interface);
            CloseHandle(self.device);
        }
    }
}

struct DeviceSet(HDEVINFO);
impl Drop for DeviceSet {
    fn drop(&mut self) {
        // SAFETY: the list this owns.
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

/// Whether a device interface path is this vendor's product and function:
/// `\\?\usb#vid_1209&pid_53c1&mi_00#…`. A device with one function has no
/// `mi_` part and is function 0.
fn names(path: &str, vendor: u16, product: u16, function: u8) -> bool {
    let Some(identity) = path.strip_prefix(r"\\?\usb#").and_then(|rest| rest.split('#').next()) else {
        return false;
    };
    let mut parts = identity.split('&');
    parts.next() == Some(&format!("vid_{vendor:04x}"))
        && parts.next() == Some(&format!("pid_{product:04x}"))
        && match parts.next() {
            Some(part) => part == format!("mi_{function:02x}") && parts.next().is_none(),
            None => function == 0,
        }
}

/// The paths of the plugged-in devices that register `guid` and are this
/// vendor's product and function.
fn paths(guid: &GUID, vendor: u16, product: u16, function: u8) -> Result<Vec<Vec<u16>>, UsbFailure> {
    // SAFETY: SetupAPI is given buffers of the sizes it asked for; the list
    // is destroyed by its guard.
    unsafe {
        let set = SetupDiGetClassDevsW(guid, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
        if set == INVALID_HANDLE_VALUE as HDEVINFO {
            return Err(UsbFailure::last());
        }
        let set = DeviceSet(set);
        let mut paths = Vec::new();
        for index in 0..64 {
            let mut data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(set.0, null(), guid, index, &mut data) == 0 {
                // ERROR_NO_MORE_ITEMS.
                if io::Error::last_os_error().raw_os_error() == Some(259) {
                    break;
                }
                return Err(UsbFailure::last());
            }
            let mut size = 0;
            SetupDiGetDeviceInterfaceDetailW(set.0, &data, null_mut(), 0, &mut size, null_mut());
            if !(8..=32768).contains(&size) {
                return Err(UsbFailure::of(ERROR));
            }
            // A u32 buffer gives the alignment the detail header needs.
            let mut buffer = vec![0u32; (size as usize).div_ceil(4)];
            buffer[0] = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let detail = buffer.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            if SetupDiGetDeviceInterfaceDetailW(set.0, &data, detail, size, null_mut(), null_mut()) == 0 {
                return Err(UsbFailure::last());
            }
            let start = ptr::addr_of!((*detail).DevicePath).cast::<u16>();
            let units = std::slice::from_raw_parts(start, (size as usize - 4) / 2);
            let Some(end) = units.iter().position(|&unit| unit == 0) else {
                return Err(UsbFailure::of(ERROR));
            };
            let path = String::from_utf16_lossy(&units[..end]).to_ascii_lowercase();
            if names(&path, vendor, product, function) {
                paths.push(units[..=end].to_vec());
            }
        }
        Ok(paths)
    }
}

impl Usb {
    fn open(guid: &GUID, vendor: u16, product: u16, function: u8) -> Result<Self, UsbFailure> {
        let mut failure = UsbFailure::from_os(2);
        for path in paths(guid, vendor, product, function)? {
            // SAFETY: the path is NUL-terminated; each handle is owned by
            // the `Usb` made here, which closes both.
            unsafe {
                let device = CreateFileW(
                    path.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                    null_mut(),
                );
                if device == INVALID_HANDLE_VALUE {
                    failure = UsbFailure::last();
                    continue;
                }
                let mut interface = null_mut();
                if WinUsb_Initialize(device, &mut interface) == 0 {
                    failure = UsbFailure::last();
                    CloseHandle(device);
                    continue;
                }
                let mut usb = Self { device, interface, described: Interface::default() };
                usb.described = usb.query()?;
                return Ok(usb);
            }
        }
        Err(failure)
    }

    fn query(&self) -> Result<Interface, UsbFailure> {
        // SAFETY: WinUSB fills the structures given, for this open interface.
        unsafe {
            let mut descriptor = USB_INTERFACE_DESCRIPTOR::default();
            if WinUsb_QueryInterfaceSettings(self.interface, 0, &mut descriptor) == 0 {
                return Err(UsbFailure::last());
            }
            let mut endpoints = Vec::new();
            for index in 0..descriptor.bNumEndpoints.min(MAX_ENDPOINTS as u8) {
                let mut pipe = WINUSB_PIPE_INFORMATION::default();
                if WinUsb_QueryPipe(self.interface, 0, index, &mut pipe) == 0 {
                    return Err(UsbFailure::last());
                }
                endpoints.push(Endpoint {
                    address: pipe.PipeId,
                    kind: pipe.PipeType as u8,
                    max_packet: pipe.MaximumPacketSize,
                });
            }
            Ok(Interface {
                class: descriptor.bInterfaceClass,
                subclass: descriptor.bInterfaceSubClass,
                protocol: descriptor.bInterfaceProtocol,
                endpoints,
            })
        }
    }

    /// The endpoint, if the interface has it and it carries data this way.
    fn endpoint(&self, address: u8, receives: bool) -> Result<(), UsbFailure> {
        let known = self.described.endpoints.iter().any(|endpoint| endpoint.address == address);
        if known && (address & 0x80 != 0) == receives { Ok(()) } else { Err(UsbFailure::of(NOT_FOUND)) }
    }

    fn timeout(&self, endpoint: u8, timeout_ms: u32) -> Result<(), UsbFailure> {
        let timeout = match timeout_ms {
            0 => USB_TIMEOUT_MS,
            asked => asked.min(USB_TIMEOUT_MS),
        };
        // SAFETY: the policy's value is the four bytes of `timeout`.
        let set = unsafe {
            WinUsb_SetPipePolicy(self.interface, endpoint, PIPE_TRANSFER_TIMEOUT, 4, ptr::from_ref(&timeout).cast())
        };
        if set == 0 { Err(UsbFailure::last()) } else { Ok(()) }
    }

    fn write(&self, endpoint: u8, timeout_ms: u32, bytes: &[u8]) -> Result<u32, UsbFailure> {
        self.endpoint(endpoint, false)?;
        self.timeout(endpoint, timeout_ms)?;
        let mut sent = 0;
        // SAFETY: the bytes are readable for their length.
        let done = unsafe {
            WinUsb_WritePipe(self.interface, endpoint, bytes.as_ptr(), bytes.len() as u32, &mut sent, null())
        };
        if done == 0 { Err(UsbFailure::last()) } else { Ok(sent) }
    }

    fn read(&self, endpoint: u8, timeout_ms: u32, buffer: &mut [u8]) -> Result<u32, UsbFailure> {
        self.endpoint(endpoint, true)?;
        self.timeout(endpoint, timeout_ms)?;
        let mut received = 0;
        // SAFETY: the buffer is writable for its length.
        let done = unsafe {
            WinUsb_ReadPipe(self.interface, endpoint, buffer.as_mut_ptr(), buffer.len() as u32, &mut received, null())
        };
        if done == 0 { Err(UsbFailure::last()) } else { Ok(received) }
    }

    fn reset(&self, endpoint: u8) -> Result<(), UsbFailure> {
        self.endpoint(endpoint, endpoint & 0x80 != 0)?;
        // SAFETY: plain calls on this open interface.
        unsafe {
            if WinUsb_ResetPipe(self.interface, endpoint) == 0 {
                return Err(UsbFailure::last());
            }
            if endpoint & 0x80 != 0 {
                WinUsb_FlushPipe(self.interface, endpoint);
            }
        }
        Ok(())
    }

    /// Ends every transfer under way, so whoever waits on one returns.
    fn abort(&self) {
        for endpoint in &self.described.endpoints {
            // SAFETY: plain call on this open interface.
            unsafe { WinUsb_AbortPipe(self.interface, endpoint.address) };
        }
    }
}

/// The devices plugins have open, by the handle each was given and who it
/// was given to.
static OPEN: LazyLock<Mutex<HashMap<u64, (u64, Arc<Usb>)>>> = LazyLock::new(Mutex::default);

fn held(owner: u64, handle: u64) -> Result<Arc<Usb>, UsbFailure> {
    match OPEN.lock().unwrap_or_else(PoisonError::into_inner).get(&handle) {
        Some((holder, usb)) if *holder == owner => Ok(Arc::clone(usb)),
        _ => Err(UsbFailure::of(NOT_FOUND)),
    }
}

/// Opens the first plugged-in device that registers the interface `guid`
/// and is this vendor's product and function.
pub(crate) fn usb_open(owner: u64, guid: [u8; 16], vendor: u16, product: u16, function: u8) -> Result<u64, UsbFailure> {
    let guid = GUID {
        data1: u32::from_le_bytes([guid[0], guid[1], guid[2], guid[3]]),
        data2: u16::from_le_bytes([guid[4], guid[5]]),
        data3: u16::from_le_bytes([guid[6], guid[7]]),
        data4: [guid[8], guid[9], guid[10], guid[11], guid[12], guid[13], guid[14], guid[15]],
    };
    let count = || OPEN.lock().unwrap_or_else(PoisonError::into_inner).values().filter(|held| held.0 == owner).count();
    if count() >= MAX_OPEN {
        return Err(UsbFailure::of(CONFLICT));
    }
    let usb = Arc::new(Usb::open(&guid, vendor, product, function)?);
    let handle = NEXT.fetch_add(1, Ordering::Relaxed);
    OPEN.lock().unwrap_or_else(PoisonError::into_inner).insert(handle, (owner, usb));
    Ok(handle)
}

pub(crate) fn usb_describe(owner: u64, handle: u64) -> Result<Interface, UsbFailure> {
    Ok(held(owner, handle)?.described.clone())
}

pub(crate) fn usb_write(owner: u64, handle: u64, endpoint: u8, timeout_ms: u32, bytes: &[u8]) -> Result<u32, UsbFailure> {
    held(owner, handle)?.write(endpoint, timeout_ms, bytes)
}

pub(crate) fn usb_read(owner: u64, handle: u64, endpoint: u8, timeout_ms: u32, buffer: &mut [u8]) -> Result<u32, UsbFailure> {
    held(owner, handle)?.read(endpoint, timeout_ms, buffer)
}

pub(crate) fn usb_reset(owner: u64, handle: u64, endpoint: u8) -> Result<(), UsbFailure> {
    held(owner, handle)?.reset(endpoint)
}

pub(crate) fn usb_close(owner: u64, handle: u64) -> bool {
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    let ours = open.get(&handle).is_some_and(|held| held.0 == owner);
    let closed = ours.then(|| open.remove(&handle)).flatten();
    drop(open);
    // A transfer still under way keeps the device until it has ended.
    closed.inspect(|(_, usb)| usb.abort()).is_some()
}

/// Closes what a plugin generation has open and its security-key prompt.
pub(crate) fn revoke(owner: u64) {
    let prompts: Vec<GUID> = PROMPTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|prompt| prompt.0 == owner)
        .map(|prompt| prompt.2)
        .collect();
    if let Some(api) = WEBAUTHN.as_ref() {
        for prompt in &prompts {
            // SAFETY: reads the one GUID.
            unsafe { (api.cancel)(prompt) };
        }
    }
    let closed: Vec<Arc<Usb>> = {
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        let handles: Vec<u64> = open.iter().filter(|(_, held)| held.0 == owner).map(|(handle, _)| *handle).collect();
        handles.into_iter().filter_map(|handle| open.remove(&handle)).map(|held| held.1).collect()
    };
    for usb in closed {
        usb.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_path_names_exactly_one_vendor_product_and_function() {
        let composite = r"\\?\usb#vid_1209&pid_53c1&mi_00#6&2f1f1d4&0&0000#{0263b512-88cb-4136-9613-5c8e109d8ef5}";
        assert!(names(composite, 0x1209, 0x53c1, 0));
        assert!(!names(composite, 0x1209, 0x53c1, 1));
        assert!(!names(composite, 0x1209, 0x4f4b, 0));
        assert!(!names(composite, 0x1208, 0x53c1, 0));
        let single = r"\\?\usb#vid_1209&pid_53c1#serial#{0263b512-88cb-4136-9613-5c8e109d8ef5}";
        assert!(names(single, 0x1209, 0x53c1, 0));
        assert!(!names(single, 0x1209, 0x53c1, 1));
        // The identity is the part before the first `#`, whatever a serial
        // number after it says.
        assert!(!names(r"\\?\usb#vid_0000&pid_0000#vid_1209&pid_53c1#{x}", 0x1209, 0x53c1, 0));
        assert!(!names(r"\\?\hid#vid_1209&pid_53c1#x#{x}", 0x1209, 0x53c1, 0));
        assert!(!names(r"\\?\usb#vid_1209&pid_53c1&mi_00&rev_01#x", 0x1209, 0x53c1, 0));
    }

    #[test]
    fn windows_errors_become_the_statuses_plugins_are_told_about() {
        for (os_error, status) in [(5, CONFLICT), (32, CONFLICT), (2, NOT_FOUND), (1167, NOT_FOUND), (121, TIMEOUT), (995, CANCELLED), (31, ERROR)] {
            assert_eq!(UsbFailure::from_os(os_error), UsbFailure { status, os_error });
        }
    }

    #[test]
    fn nothing_is_open_for_a_plugin_that_opened_nothing() {
        // No such device exists: the interface GUID is made up.
        let missing = usb_open(7, [0x5a; 16], 0xffff, 0xfffe, 0);
        assert_eq!(missing.map_err(|failure| failure.status), Err(NOT_FOUND));
        assert_eq!(usb_describe(7, 1).map_err(|failure| failure.status), Err(NOT_FOUND));
        assert_eq!(usb_write(7, 1, 1, 0, b"x").map_err(|failure| failure.status), Err(NOT_FOUND));
        assert!(!usb_close(7, 1));
        revoke(7);
    }
}
