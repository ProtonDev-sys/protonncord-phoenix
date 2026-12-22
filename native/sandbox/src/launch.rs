//! Starts a process that can reach nothing: no files but the ones it is
//! granted, no network, no other process, no window, keyboard, screen or
//! clipboard. It keeps only the handles it is given.
//!
//! Three walls, each closing what the others leave open:
//!
//! - An **AppContainer** of its own, with no capabilities, and of the less
//!   privileged kind. Windows refuses it every file, registry key, pipe,
//!   process and device that does not name the container, and all network.
//!   It is not counted among "all application packages" either, which is
//!   who the registry and `Program Files` are open to.
//! - **No win32k**: every window, input, clipboard, screen and GDI call
//!   fails, so it cannot watch the keyboard or read the screen, and a DLL
//!   that needs `user32` does not load at all.
//! - A **job** that allows one process, caps its memory, and ends it when
//!   the host goes away.
//!
//! And the only code it runs is what was installed: it can neither make
//! memory executable nor load a library it wrote itself, so a plugin cannot
//! fetch another to run in its place.

use std::{
    ffi::{OsStr, c_void},
    io,
    mem::{size_of, size_of_val, zeroed},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    sync::{Mutex, PoisonError},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree, WAIT_OBJECT_0},
    Security::{
        ACL,
        Authorization::{
            ConvertSidToStringSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW,
            SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
            TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
        },
        AllocateAndInitializeSid, DACL_SECURITY_INFORMATION, EqualSid, FreeSid, GetSecurityDescriptorControl,
        Isolation::{
            CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
        },
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_CAPABILITIES, SID_IDENTIFIER_AUTHORITY,
    },
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_UI_RESTRICTIONS,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicUIRestrictions,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        },
        Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW},
        SystemInformation::GetSystemDirectoryW,
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
            PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, ResumeThread, STARTUPINFOEXW,
            TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

/// Every `JOB_OBJECT_UILIMIT_*`: no handles from outside the job, no
/// clipboard, no global atoms, no desktops, no display or system settings,
/// no logging the user off.
const UI_LIMIT_ALL: u32 = 0x1ff;

// `PROCESS_CREATION_MITIGATION_POLICY_*_ALWAYS_ON`, which the bindings lack.
const HEAP_TERMINATE: u64 = 1 << 12;
const BOTTOM_UP_ASLR: u64 = 1 << 16;
const HIGH_ENTROPY_ASLR: u64 = 1 << 20;
const STRICT_HANDLE_CHECKS: u64 = 1 << 24;
const WIN32K_DISABLE: u64 = 1 << 28;
const EXTENSION_POINT_DISABLE: u64 = 1 << 32;
const PROHIBIT_DYNAMIC_CODE: u64 = 1 << 36;
const FONT_DISABLE: u64 = 1 << 48;
const IMAGE_LOAD_NO_REMOTE: u64 = 1 << 52;
/// What the process writes carries a low label, wherever it is.
const IMAGE_LOAD_NO_LOW_LABEL: u64 = 1 << 56;
const IMAGE_LOAD_PREFER_SYSTEM32: u64 = 1 << 60;
/// `PROCESS_CREATION_CHILD_PROCESS_RESTRICTED`: it may start no process,
/// whatever becomes of the job.
const NO_CHILDREN: u32 = 1;
/// `PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT`: what Windows opens
/// to every app in a container is not open to this one. That is most of
/// the registry, the user's part of it included, and the folders programs
/// are installed in.
const NOT_EVERY_PACKAGE: u32 = 1;

/// Read and run, as a file's permissions spell it.
const READ_EXECUTE: u32 = 0x0012_00a9;
/// Read, write, execute and delete; not changing who may.
const MODIFY: u32 = 0x0013_01bf;
const INHERIT_TO_CHILDREN: u8 = 0x1 | 0x2;
/// Marks an entry a folder took from its parent.
const INHERITED: u8 = 0x10;
const SE_DACL_PROTECTED: u16 = 0x1000;

/// Held while a path's permissions are read, changed and written back.
static CHANGING: Mutex<()> = Mutex::new(());

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// The identity Windows gives a container, derived from its name alone.
pub struct Container(PSID);

// SAFETY: a SID is plain memory owned by this value.
unsafe impl Send for Container {}
unsafe impl Sync for Container {}

/// Whether Windows already has an AppContainer profile registered for `sid`
/// under `HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings\<SID>`.
fn profile_registered(sid: PSID) -> bool {
    let mut sid_string: *mut u16 = null_mut();
    // SAFETY: `sid` is a valid derived SID; `sid_string` is freed via `LocalFree`.
    if unsafe { ConvertSidToStringSidW(sid, &mut sid_string) } == 0 || sid_string.is_null() {
        return false;
    }
    // SAFETY: `sid_string` is NUL-terminated UTF-16 allocated by Windows.
    let sid_slice = unsafe {
        let mut len = 0;
        while *sid_string.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(sid_string, len)
    };
    const PREFIX: &str =
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings\";
    let mut subkey: Vec<u16> = Vec::with_capacity(PREFIX.len() + sid_slice.len() + 1);
    subkey.extend(PREFIX.encode_utf16());
    subkey.extend_from_slice(sid_slice);
    subkey.push(0);
    // SAFETY: `sid_string` came from `ConvertSidToStringSidW` and is no longer used.
    unsafe { LocalFree(sid_string.cast()) };

    let mut key: HKEY = null_mut();
    // SAFETY: `subkey` is NUL-terminated; `key` is closed immediately on success.
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key) };
    if status == ERROR_SUCCESS {
        unsafe { RegCloseKey(key) };
        true
    } else {
        false
    }
}

impl Container {
    /// The container called `name` (at most 64 letters, digits, dots and
    /// dashes), registered with Windows the first time it is asked for: a
    /// process cannot start in a container Windows has not heard of.
    pub fn named(name: &str) -> io::Result<Self> {
        const ALREADY_EXISTS: i32 = 0x8007_00b7_u32 as i32;
        let name = wide(name.as_ref());
        // Fast path: derive the SID locally (~1 us) and check if Windows already
        // registered this container profile in HKCU, avoiding the UserEnv RPC
        // and global mutex on every warm startup.
        let mut derived = null_mut();
        // SAFETY: `name` is NUL-terminated and `derived` is writable.
        if unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut derived) } >= 0
            && !derived.is_null()
        {
            if profile_registered(derived) {
                return Ok(Self(derived));
            }
            // SAFETY: `derived` came from `DeriveAppContainerSidFromAppContainerName`.
            unsafe { FreeSid(derived) };
        }
        // Windows refuses to register one container twice at once.
        static REGISTERING: Mutex<()> = Mutex::new(());
        let _registering = REGISTERING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut result = 0;
        // Another Phoenix may be registering the same one right now.
        for attempt in 0..5 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            let mut sid = null_mut();
            // SAFETY: the strings are NUL-terminated and the slot is writable.
            result = unsafe {
                CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut sid)
            };
            if result == ALREADY_EXISTS {
                // SAFETY: as above.
                result = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
            }
            if result >= 0 {
                return Ok(Self(sid));
            }
        }
        Err(io::Error::from_raw_os_error(result))
    }

    /// Every container of the kind [`launch`] starts at once, for what
    /// none of them needs keeping from: Windows' own libraries are open to
    /// them the same way.
    pub fn every() -> io::Result<Self> {
        // S-1-15-2-2, "all restricted application packages".
        let authority = SID_IDENTIFIER_AUTHORITY { Value: [0, 0, 0, 0, 0, 15] };
        let mut sid = null_mut();
        // SAFETY: two sub-authorities are given and the slot is writable.
        if unsafe { AllocateAndInitializeSid(&authority, 2, 2, 2, 0, 0, 0, 0, 0, 0, &mut sid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sid))
    }

    /// Lets the container read and run `path`, or with `write` change it
    /// too; a folder passes that on to everything in it. Does nothing when
    /// the path already allows it, which is every run but the first.
    pub fn grant(&self, path: &Path, write: bool) -> io::Result<()> {
        let folder = path.is_dir();
        let access = if write { MODIFY } else { READ_EXECUTE };
        let name = wide(path.as_os_str());
        let already_allowed = |listed: &Listed| {
            listed.entries().any(|entry| {
                entry.allows(self.0)
                    && entry.mask & access == access
                    && (!folder || entry.flags & INHERIT_TO_CHILDREN == INHERIT_TO_CHILDREN)
            })
        };
        // Optimistic lock-free read check so parallel plugin startups never
        // serialize on `CHANGING` when ACLs are already in place.
        if let Ok(listed) = Listed::of(&name)
            && already_allowed(&listed)
        {
            return Ok(());
        }
        let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
        let listed = Listed::of(&name)?;
        if already_allowed(&listed) {
            return Ok(());
        }
        let entry = EXPLICIT_ACCESS_W {
            grfAccessPermissions: access,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: if folder { u32::from(INHERIT_TO_CHILDREN) } else { 0 },
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: self.0.cast(),
            },
        };
        let mut updated: *mut ACL = null_mut();
        // SAFETY: one entry naming a live SID, added to a live list; the
        // new list is freed below.
        let status = unsafe {
            let status = SetEntriesInAclW(1, &entry, listed.list, &mut updated);
            let status = if status == ERROR_SUCCESS {
                SetNamedSecurityInfoW(
                    name.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    updated,
                    null_mut(),
                )
            } else {
                status
            };
            LocalFree(updated.cast());
            status
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }

    /// Keeps the container out of `path`, a folder inside one it may change:
    /// the folder stops taking permissions from its parent, and keeps the
    /// ones it had for everyone else. Without `DELETE` on it, the container
    /// can neither remove nor replace it.
    pub fn withhold(&self, path: &Path) -> io::Result<()> {
        let name = wide(path.as_os_str());
        if let Ok(listed) = Listed::of(&name)
            && listed.protected
            && !listed.entries().any(|entry| entry.names(self.0))
        {
            return Ok(());
        }
        let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
        let listed = Listed::of(&name)?;
        if listed.protected && !listed.entries().any(|entry| entry.names(self.0)) {
            return Ok(());
        }
        // The same list, as the folder's own: every entry but the
        // container's, none of them marked as inherited any more.
        // SAFETY: the list is live and as long as its header says.
        let header = unsafe { listed.list.read_unaligned() };
        let mut kept: Vec<u8> = Vec::with_capacity(usize::from(header.AclSize));
        let mut count = 0u16;
        for entry in listed.entries() {
            if entry.names(self.0) {
                continue;
            }
            let at = kept.len();
            kept.extend_from_slice(entry.bytes);
            kept[at + 1] &= !INHERITED;
            count += 1;
        }
        let size = (size_of::<ACL>() + kept.len()) as u16;
        let mut list: Vec<u8> = Vec::with_capacity(usize::from(size));
        list.extend_from_slice(&[header.AclRevision, 0]);
        list.extend_from_slice(&size.to_le_bytes());
        list.extend_from_slice(&count.to_le_bytes());
        list.extend_from_slice(&[0, 0]);
        list.extend_from_slice(&kept);
        // SAFETY: `list` is a well-formed ACL; the name is NUL-terminated.
        let status = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                list.as_ptr().cast(),
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }

    /// Unregisters the container called `name` and removes its folder.
    pub fn forget(name: &str) {
        let name = wide(name.as_ref());
        // SAFETY: the name is NUL-terminated.
        unsafe { DeleteAppContainerProfile(name.as_ptr()) };
    }
}

/// One entry of a permission list.
struct Entry<'a> {
    kind: u8,
    flags: u8,
    mask: u32,
    bytes: &'a [u8],
}

impl Entry<'_> {
    /// Whether the entry is about `sid` at all.
    fn names(&self, sid: PSID) -> bool {
        // Allow and deny entries hold their SID after the header and mask.
        // SAFETY: an entry of these kinds is at least that long, and both
        // SIDs are valid.
        self.kind <= 1 && self.bytes.len() > 8 && unsafe { EqualSid(self.bytes[8..].as_ptr().cast_mut().cast(), sid) } != 0
    }

    fn allows(&self, sid: PSID) -> bool {
        self.kind == 0 && self.names(sid)
    }
}

/// A file's or folder's permission list, as Windows returns it.
struct Listed {
    list: *mut ACL,
    descriptor: PSECURITY_DESCRIPTOR,
    /// Whether it has stopped taking permissions from its parent.
    protected: bool,
}

impl Listed {
    fn of(name: &[u16]) -> io::Result<Self> {
        let mut list: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: the name is NUL-terminated; the outputs are writable and
        // the descriptor is freed when this value is dropped.
        let status = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut list,
                null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: the descriptor was just returned.
        unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) };
        Ok(Self { list, descriptor, protected: control & SE_DACL_PROTECTED != 0 })
    }

    fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        // SAFETY: the list is live for as long as `self`, and as long as
        // its header says. A null list has no entries.
        let bytes: &[u8] = unsafe {
            if self.list.is_null() {
                &[]
            } else {
                let size = usize::from(self.list.read_unaligned().AclSize);
                std::slice::from_raw_parts(self.list.cast::<u8>(), size)
            }
        };
        let count = if bytes.len() >= 8 { u16::from_le_bytes([bytes[4], bytes[5]]) } else { 0 };
        let mut rest = bytes.get(size_of::<ACL>()..).unwrap_or(&[]);
        (0..count).map_while(move |_| {
            let size = usize::from(u16::from_le_bytes([*rest.get(2)?, *rest.get(3)?]));
            if size < 8 || size > rest.len() {
                return None;
            }
            let (entry, after) = rest.split_at(size);
            rest = after;
            Some(Entry {
                kind: entry[0],
                flags: entry[1],
                mask: u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]),
                bytes: entry,
            })
        })
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        // SAFETY: the descriptor, which holds the list, is freed once.
        unsafe { LocalFree(self.descriptor) };
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the SID came from `DeriveAppContainerSidFromAppContainerName`.
        unsafe { FreeSid(self.0) };
    }
}

/// A running sandboxed process. Dropping it ends the process.
pub struct Process {
    process: HANDLE,
    job: HANDLE,
    id: u32,
}

// SAFETY: process and job handles may be used from any thread.
unsafe impl Send for Process {}
unsafe impl Sync for Process {}

impl Process {
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The process's handle, for duplicating handles into it.
    pub fn handle(&self) -> HANDLE {
        self.process
    }

    pub fn kill(&self) {
        // SAFETY: the handle is live for as long as `self` is.
        unsafe { TerminateProcess(self.process, 1) };
    }

    /// The exit code, once the process has ended within `milliseconds`.
    pub fn wait(&self, milliseconds: u32) -> Option<u32> {
        // SAFETY: the handle is live for as long as `self` is.
        unsafe {
            if WaitForSingleObject(self.process, milliseconds) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0;
            GetExitCodeProcess(self.process, &mut code);
            Some(code)
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
        // SAFETY: both handles are owned by this value and closed once.
        // Closing the job ends anything still in it.
        unsafe {
            CloseHandle(self.process);
            CloseHandle(self.job);
        }
    }
}

/// A process attribute list in its own buffer.
struct Attributes(Vec<usize>);

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: the first call only reports the size needed.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        // SAFETY: the buffer is as large as was asked for.
        if unsafe { InitializeProcThreadAttributeList(buffer.as_mut_ptr().cast(), count, 0, &mut size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buffer))
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    /// # Safety
    /// `value` must stay where it is until the process has been created.
    unsafe fn set<T: ?Sized>(&mut self, attribute: u32, value: &T) -> io::Result<()> {
        // SAFETY: the list is initialised; the caller keeps `value` alive.
        let updated = unsafe {
            UpdateProcThreadAttribute(
                self.list(),
                0,
                attribute as usize,
                (value as *const T).cast::<c_void>(),
                size_of_val(value),
                null_mut(),
                null(),
            )
        };
        if updated == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the list was initialised in `new`.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// Starts `exe` with `arguments` inside `container`, holding `handles` (which
/// must be inheritable) and nothing else of the host's, with at most
/// `memory` bytes.
pub fn launch(
    exe: &Path,
    arguments: &str,
    container: &Container,
    handles: &[HANDLE],
    memory: usize,
    environment: &[(String, std::ffi::OsString)],
) -> io::Result<Process> {
    let capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: container.0,
        Capabilities: null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    };
    let policy: u64 = HEAP_TERMINATE
        | BOTTOM_UP_ASLR
        | HIGH_ENTROPY_ASLR
        | STRICT_HANDLE_CHECKS
        | WIN32K_DISABLE
        | EXTENSION_POINT_DISABLE
        | PROHIBIT_DYNAMIC_CODE
        | FONT_DISABLE
        | IMAGE_LOAD_NO_REMOTE
        | IMAGE_LOAD_NO_LOW_LABEL
        | IMAGE_LOAD_PREFER_SYSTEM32;
    let mut attributes = Attributes::new(5)?;
    // SAFETY: all five values outlive `CreateProcessW` below.
    unsafe {
        attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &policy)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, &NO_CHILDREN)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, &NOT_EVERY_PACKAGE)?;
        if !handles.is_empty() {
            attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles)?;
        }
    }
    // SAFETY: plain values.
    let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = attributes.list();

    let mut system = [0u16; 260];
    // SAFETY: the buffer is as long as stated.
    unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) };
    // Nothing of the host's environment, which names the user's folders
    // and may hold secrets, but the two entries Windows will not start a
    // contained process without. It rewrites `LOCALAPPDATA` to the
    // container's own folder, and adds `TEMP` inside it.
    // Besides those, only what the caller names: for a plugin, the
    // variables its user approved.
    const OWN: [&str; 2] = ["SystemRoot", "LOCALAPPDATA"];
    let own = OWN.iter().filter_map(|name| Some(((*name).to_owned(), std::env::var_os(name)?)));
    let named = environment.iter().filter(|(name, value)| {
        !OWN.iter().any(|own| own.eq_ignore_ascii_case(name))
            && !name.is_empty()
            && !name.contains(['=', '\0'])
            && !value.encode_wide().any(|unit| unit == 0)
    });
    let mut block: Vec<u16> = Vec::new();
    for (name, value) in own.chain(named.cloned()) {
        block.extend(name.encode_utf16().chain(['=' as u16]).chain(value.encode_wide()).chain([0]));
    }
    block.push(0);
    let environment = block;

    let application = wide(exe.as_os_str());
    let mut command = wide(format!("\"{}\" {arguments}", exe.display()).as_ref());
    // SAFETY: plain values.
    let mut created: PROCESS_INFORMATION = unsafe { zeroed() };
    // SAFETY: every string is NUL-terminated and outlives the call, as do
    // the attribute list and what it points to.
    let ok = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            // With no list of handles, inheriting would hand over every
            // inheritable one the host has.
            i32::from(!handles.is_empty()),
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            environment.as_ptr().cast(),
            system.as_ptr(),
            &startup.StartupInfo,
            &mut created,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // From here the process is ended on any failure, by `Process::drop`.
    // SAFETY: no name or security: the job is reachable by this handle only.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    let process = Process { process: created.hProcess, job, id: created.dwProcessId };
    let confined = (|| {
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: plain values.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_JOB_MEMORY;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.JobMemoryLimit = memory;
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: UI_LIMIT_ALL };
        // SAFETY: each buffer is the structure its class names; the
        // process is suspended, so it runs nothing before it is confined.
        unsafe {
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) == 0
                || SetInformationJobObject(
                    job,
                    JobObjectBasicUIRestrictions,
                    (&raw const ui).cast(),
                    size_of_val(&ui) as u32,
                ) == 0
                || AssignProcessToJobObject(job, created.hProcess) == 0
                || ResumeThread(created.hThread) == u32::MAX
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    })();
    // SAFETY: the thread handle is owned here and not used again.
    unsafe { CloseHandle(created.hThread) };
    confined.map(|()| process)
}
