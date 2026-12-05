//! `no-rpc`: other programs cannot talk to Discord through its local RPC,
//! as Equicord's NoRPC does.
//!
//! Phoenix serves local RPC two ways: WebSocket on the first free port of
//! 6463 to 6472, and the named pipe `discord-ipc-N` (the first free N),
//! made with `FILE_FLAG_FIRST_PIPE_INSTANCE` and then once more after each
//! client connects, so one instance always waits. All of it goes through
//! Phoenix's imports of `listen`, `accept` and `CreateNamedPipeW`, which the
//! tweak replaces.
//!
//! While a plugin asks, a connection accepted on an RPC port is closed at
//! once and Phoenix is told there was none (`WSAEWOULDBLOCK`), so it keeps
//! listening. The next pipe instance is made under a name of the host's
//! own, which no RPC client looks for, and the instance already waiting
//! under the real name is moved on by connecting to it and closing; when
//! the tweak ends, the instance waiting under the host's name is moved on
//! the same way, so Phoenix makes the next one under the real name again.
//! The first instance keeps its real name, so Phoenix still finds the
//! right free N beside other Discord clients.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use std::{
    ffi::c_void,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{CreateFileW, OPEN_EXISTING},
};

const IMPORTS: [(&str, &str); 3] =
    [("ws2_32.dll", "listen"), ("ws2_32.dll", "accept"), ("kernel32.dll", "CreateNamedPipeW")];
const PORTS: std::ops::RangeInclusive<u16> = 6463..=6472;
const PIPE: &str = r"\pipe\discord-ipc-";
const FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
const INVALID_SOCKET: usize = usize::MAX;
const WSAEWOULDBLOCK: i32 = 10035;

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn getsockname(socket: usize, name: *mut u8, length: *mut i32) -> i32;
    fn closesocket(socket: usize) -> i32;
    fn WSASetLastError(error: i32);
}

pub(crate) const TWEAK: Tweak = Tweak {
    title: "No local RPC",
    sites: &["import_listen", "import_accept", "import_create_named_pipe"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_NO_RPC,
    feature: "client.no-rpc",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

static ON: AtomicBool = AtomicBool::new(false);
static ORIGINALS: [AtomicUsize; 3] = [AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)];
/// The pipe's real name, once Phoenix has made its first instance.
static REAL: Mutex<Option<Vec<u16>>> = Mutex::new(None);
/// The host's names of instances made while the tweak was on.
static OURS: Mutex<Vec<Vec<u16>>> = Mutex::new(Vec::new());
static NEXT: AtomicUsize = AtomicUsize::new(0);

type Listen = unsafe extern "system" fn(usize, i32) -> i32;
type Accept = unsafe extern "system" fn(usize, *mut c_void, *mut i32) -> usize;
type CreateNamedPipe =
    unsafe extern "system" fn(*const u16, u32, u32, u32, u32, u32, u32, *const c_void) -> *mut c_void;

fn find(image: &Image) -> Vec<Site> {
    IMPORTS.iter().map(|&(dll, name)| image.find_import(dll, name).ok_or_else(|| format!("Phoenix does not import {name}"))).collect()
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    for (&(dll, name), &site) in IMPORTS.iter().zip(sites) {
        if image.find_import(dll, name) != Some(site) {
            return Err(format!("the import slot of {name} moved"));
        }
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let detours = [listen as *const () as usize, accept as *const () as usize, create_named_pipe as *const () as usize];
    for (index, (&site, detour)) in sites.iter().zip(detours).enumerate() {
        let original = image.read_usize(site).filter(|&address| address != 0).ok_or("an import is not bound")?;
        ORIGINALS[index].store(original, Ordering::Release);
        // SAFETY: the caller guarantees nothing calls through the slot yet;
        // the detour has the function's signature.
        unsafe { image.patch(site, &detour.to_le_bytes())? };
    }
    Ok(())
}

/// The local port of `socket`, if it is bound to one.
fn port(socket: usize) -> Option<u16> {
    let mut address = [0u8; 128];
    let mut length = address.len() as i32;
    // SAFETY: the buffer and its length are valid for the call.
    if unsafe { getsockname(socket, address.as_mut_ptr(), &mut length) } != 0 || length < 4 {
        return None;
    }
    // AF_INET and AF_INET6 both keep the port, big-endian, at offset 2.
    Some(u16::from_be_bytes([address[2], address[3]]))
}

unsafe extern "system" fn listen(socket: usize, backlog: i32) -> i32 {
    // SAFETY: installed before the slot is used.
    let original: Listen = unsafe { std::mem::transmute(ORIGINALS[0].load(Ordering::Acquire)) };
    // SAFETY: Phoenix's own arguments.
    let result = unsafe { original(socket, backlog) };
    if result == 0
        && let Some(port) = port(socket).filter(|port| PORTS.contains(port))
    {
        let _ = std::panic::catch_unwind(|| crate::log("client", "INFO", &format!("Phoenix's local RPC listens on port {port}")));
    }
    result
}

unsafe extern "system" fn accept(socket: usize, address: *mut c_void, length: *mut i32) -> usize {
    // SAFETY: installed before the slot is used.
    let original: Accept = unsafe { std::mem::transmute(ORIGINALS[1].load(Ordering::Acquire)) };
    // SAFETY: Phoenix's own arguments.
    let client = unsafe { original(socket, address, length) };
    if client == INVALID_SOCKET || !ON.load(Ordering::Relaxed) || !port(socket).is_some_and(|port| PORTS.contains(&port)) {
        return client;
    }
    // SAFETY: the socket was just accepted and is Phoenix's to forget.
    unsafe {
        closesocket(client);
        WSASetLastError(WSAEWOULDBLOCK);
    }
    let _ = std::panic::catch_unwind(|| crate::log("client", "INFO", "kept a client out of the local RPC port"));
    INVALID_SOCKET
}

/// The NUL-terminated wide string at `text`, without the NUL.
///
/// # Safety
/// `text` is null or a NUL-terminated wide string.
unsafe fn wide(text: *const u16) -> Option<Vec<u16>> {
    if text.is_null() {
        return None;
    }
    let mut length = 0;
    // SAFETY: the caller guarantees the terminator.
    while unsafe { *text.add(length) } != 0 && length < 512 {
        length += 1;
    }
    // SAFETY: `length` characters were just read.
    Some(unsafe { std::slice::from_raw_parts(text, length) }.to_vec())
}

fn is_rpc_pipe(name: &[u16]) -> bool {
    String::from_utf16_lossy(name).to_ascii_lowercase().contains(PIPE)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_named_pipe(
    name: *const u16,
    open: u32,
    mode: u32,
    instances: u32,
    out: u32,
    input: u32,
    timeout: u32,
    security: *const c_void,
) -> *mut c_void {
    // SAFETY: installed before the slot is used.
    let original: CreateNamedPipe = unsafe { std::mem::transmute(ORIGINALS[2].load(Ordering::Acquire)) };
    // SAFETY: Phoenix's name, NUL-terminated.
    let Some(real) = (unsafe { wide(name) }).filter(|real| is_rpc_pipe(real)) else {
        // SAFETY: Phoenix's own arguments.
        return unsafe { original(name, open, mode, instances, out, input, timeout, security) };
    };
    if open & FIRST_PIPE_INSTANCE != 0 {
        // SAFETY: Phoenix's own arguments.
        let pipe = unsafe { original(name, open, mode, instances, out, input, timeout, security) };
        if pipe != INVALID_HANDLE_VALUE {
            let _ = std::panic::catch_unwind(|| {
                let shown = String::from_utf16_lossy(&real);
                let shown = shown.rsplit('\\').next().unwrap_or_default();
                crate::log("client", "INFO", &format!("Phoenix's local RPC pipe is {shown}"));
            });
            *REAL.lock().unwrap_or_else(PoisonError::into_inner) = Some(real);
            if ON.load(Ordering::Relaxed) {
                move_on_later(vec![REAL.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default()]);
            }
        }
        return pipe;
    }
    if !ON.load(Ordering::Relaxed) {
        // SAFETY: Phoenix's own arguments.
        return unsafe { original(name, open, mode, instances, out, input, timeout, security) };
    }
    let ours: Vec<u16> = format!(r"\\.\pipe\protonncord-no-rpc-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
        .encode_utf16()
        .collect();
    let terminated: Vec<u16> = ours.iter().copied().chain([0]).collect();
    // SAFETY: Phoenix's arguments but the name, which is NUL-terminated.
    let pipe = unsafe { original(terminated.as_ptr(), open, mode, instances, out, input, timeout, security) };
    if pipe != INVALID_HANDLE_VALUE {
        OURS.lock().unwrap_or_else(PoisonError::into_inner).push(ours);
        let _ = std::panic::catch_unwind(|| crate::log("client", "INFO", "kept the local RPC pipe from new clients"));
    }
    pipe
}

/// Connects to each named pipe and closes at once, so the instance
/// waiting there is used up and Phoenix makes the next one. Runs on its own
/// thread: Phoenix may still be setting the instance up.
fn move_on_later(names: Vec<Vec<u16>>) {
    let _ = std::thread::Builder::new().name("protoncord-no-rpc".into()).spawn(move || {
        for name in names {
            let path: Vec<u16> = name.iter().copied().chain([0]).collect();
            for _ in 0..20 {
                // SAFETY: a NUL-terminated pipe name; the handle is closed
                // at once.
                let handle = unsafe {
                    CreateFileW(path.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
                };
                if handle != INVALID_HANDLE_VALUE {
                    // SAFETY: the handle was just opened.
                    unsafe { CloseHandle(handle) };
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    });
}

fn apply(value: Option<&str>) {
    let on = value.is_some();
    if ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    if on {
        if let Some(real) = REAL.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            move_on_later(vec![real]);
        }
    } else {
        let ours = std::mem::take(&mut *OURS.lock().unwrap_or_else(PoisonError::into_inner));
        move_on_later(ours);
    }
}
