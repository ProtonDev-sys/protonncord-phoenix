//! `protoncord.storage` v1: per-plugin namespaced transactional key-value store.
//!
//! Each namespace maps to `<plugin_data_dir>/storage/ns-<namespace>.kv` paired
//! with an OS-backed lock file `<plugin_data_dir>/storage/ns-<namespace>.lock`.
//!
//! Cross-process safety (`--multi-instance`):
//! - Byte 0 of the lock file is an exclusive non-blocking writer lock held from
//!   `begin(TX_WRITE)` through the atomic replacement in `commit()` (or until
//!   `abort()`), so two processes can never interleave writers or lose updates.
//! - Byte 1 of the lock file is a short-lived reader/writer I/O lock: readers
//!   take a shared lock while refreshing the committed snapshot at `begin()`,
//!   and writers take an exclusive lock around `MoveFileExW`. Readers therefore
//!   never block on long-lived write transactions and never collide with
//!   atomic replacement on Windows.

use super::generation::catch_plugin_status;
use protoncord_phoenix_api::{
    BUFFER_TOO_SMALL, CONFLICT, DENIED, ERROR, INVALID_ARGUMENT, INVALID_HANDLE, INVALID_STATE,
    KeyVisitorFn, NOT_FOUND, OK, PcBytes, PcHandle, Status, TX_READ, TX_WRITE,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{ERROR_LOCK_VIOLATION, HANDLE},
    Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, MOVEFILE_REPLACE_EXISTING,
        MOVEFILE_WRITE_THROUGH, MoveFileExW, UnlockFileEx,
    },
    System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0},
};

const MAGIC: [u8; 4] = *b"PCKV";
const FORMAT_VERSION: u32 = 1;
const HEADER_SIZE: usize = 16;
const MAX_NAMESPACE_LEN: usize = 64;
const MAX_KEY_LEN: usize = 4 * 1024;
const MAX_VALUE_LEN: usize = 16 * 1024 * 1024;
/// Upper bound on an entire encoded namespace file to avoid unbounded memory
/// growth when loading or encoding.
const MAX_NAMESPACE_BYTES: usize = 64 * 1024 * 1024;

const WRITER_LOCK_OFFSET: u32 = 0;
const IO_LOCK_OFFSET: u32 = 1;

static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn overlapped_at(offset: u32) -> OVERLAPPED {
    OVERLAPPED {
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: offset,
                OffsetHigh: 0,
            },
        },
        ..Default::default()
    }
}

fn open_lock_file(root: &Path, namespace: &str) -> io::Result<File> {
    fs::create_dir_all(root)?;
    let path = root.join(format!("ns-{namespace}.lock"));
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn lock_byte(file: &File, offset: u32, flags: u32) -> io::Result<()> {
    let mut overlapped = overlapped_at(offset);
    // SAFETY: `file` is a valid open Win32 file handle and `overlapped` stays
    // alive for the synchronous `LockFileEx` call.
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle() as HANDLE,
            flags,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn unlock_byte(file: &File, offset: u32) {
    let mut overlapped = overlapped_at(offset);
    // SAFETY: releases a byte range previously locked on this handle.
    unsafe { UnlockFileEx(file.as_raw_handle() as HANDLE, 0, 1, 0, &mut overlapped) };
}

/// Exclusive OS-backed lock on byte 0 of `ns-<namespace>.lock`, held for the
/// lifetime of an active write transaction through atomic file replacement.
struct WriterLock {
    file: File,
}

impl WriterLock {
    fn try_acquire(root: &Path, namespace: &str) -> Result<Self, Status> {
        let file = open_lock_file(root, namespace).map_err(|_| ERROR)?;
        match lock_byte(
            &file,
            WRITER_LOCK_OFFSET,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
        ) {
            Ok(()) => Ok(Self { file }),
            Err(error) if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) => {
                Err(CONFLICT)
            }
            Err(_) => Err(ERROR),
        }
    }

    /// Acquires the short-lived exclusive I/O lock (byte 1) around
    /// `MoveFileExW` so concurrent readers never observe a sharing error.
    fn lock_io_exclusive(&self) -> io::Result<IoLockGuard<'_>> {
        lock_byte(&self.file, IO_LOCK_OFFSET, LOCKFILE_EXCLUSIVE_LOCK)?;
        Ok(IoLockGuard { file: &self.file })
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        unlock_byte(&self.file, WRITER_LOCK_OFFSET);
    }
}

struct IoLockGuard<'a> {
    file: &'a File,
}

impl Drop for IoLockGuard<'_> {
    fn drop(&mut self) {
        unlock_byte(self.file, IO_LOCK_OFFSET);
    }
}

/// Short-lived shared OS lock on byte 1 of `ns-<namespace>.lock` held while a
/// read transaction loads the latest committed file from disk.
struct ReadIoLock {
    file: File,
}

impl ReadIoLock {
    fn acquire(root: &Path, namespace: &str) -> io::Result<Self> {
        let file = open_lock_file(root, namespace)?;
        lock_byte(&file, IO_LOCK_OFFSET, 0)?;
        Ok(Self { file })
    }
}

impl Drop for ReadIoLock {
    fn drop(&mut self) {
        unlock_byte(&self.file, IO_LOCK_OFFSET);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TxMode {
    Read,
    Write,
}

struct NamespaceState {
    active_writer: Option<PcHandle>,
}

struct TransactionState {
    namespace: String,
    mode: TxMode,
    snapshot: Arc<BTreeMap<Vec<u8>, Vec<u8>>>,
    writes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    write_lock: Option<WriterLock>,
}

struct StorageState {
    revoked: bool,
    next_handle: PcHandle,
    namespaces: HashMap<String, NamespaceState>,
    transactions: HashMap<PcHandle, TransactionState>,
}

/// Per-plugin key-value store rooted under the plugin's persistent data dir.
pub(crate) struct PluginStorage {
    root: PathBuf,
    state: Mutex<StorageState>,
}

impl PluginStorage {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            state: Mutex::new(StorageState {
                revoked: false,
                next_handle: 1,
                namespaces: HashMap::new(),
                transactions: HashMap::new(),
            }),
        }
    }

    fn namespace_path(&self, namespace: &str) -> PathBuf {
        self.root.join(format!("ns-{namespace}.kv"))
    }

    pub(crate) fn begin(&self, namespace: &str, raw_mode: u32) -> Result<PcHandle, Status> {
        if !valid_namespace(namespace) {
            return Err(INVALID_ARGUMENT);
        }
        let mode = match raw_mode {
            TX_READ => TxMode::Read,
            TX_WRITE => TxMode::Write,
            _ => return Err(INVALID_ARGUMENT),
        };
        if self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .revoked
        {
            return Err(INVALID_STATE);
        }
        let path = self.namespace_path(namespace);

        // Acquire cross-process synchronization and always refresh the
        // committed snapshot from disk so multi-instance Phoenix processes
        // never read stale cached snapshots or lose updates.
        let (loaded, write_lock) = match mode {
            TxMode::Write => {
                let lock = WriterLock::try_acquire(&self.root, namespace)?;
                let loaded = load_file(&path).map_err(|_| ERROR)?;
                (loaded, Some(lock))
            }
            TxMode::Read => {
                let _io = ReadIoLock::acquire(&self.root, namespace).map_err(|_| ERROR)?;
                let loaded = load_file(&path).map_err(|_| ERROR)?;
                (loaded, None)
            }
        };

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *state;
        if state.revoked {
            // Generation revoked while disk I/O was in progress; dropping
            // `write_lock` immediately releases byte 0.
            return Err(INVALID_STATE);
        }
        let ns = state
            .namespaces
            .entry(namespace.to_owned())
            .or_insert_with(|| NamespaceState {
                active_writer: None,
            });
        if mode == TxMode::Write && ns.active_writer.is_some() {
            return Err(CONFLICT);
        }
        let snapshot = Arc::new(loaded);
        let handle = state.next_handle;
        state.next_handle = state.next_handle.wrapping_add(1).max(1);
        if mode == TxMode::Write {
            ns.active_writer = Some(handle);
        }
        state.transactions.insert(
            handle,
            TransactionState {
                namespace: namespace.to_owned(),
                mode,
                snapshot,
                writes: BTreeMap::new(),
                write_lock,
            },
        );
        Ok(handle)
    }

    pub(crate) fn get(
        &self,
        handle: PcHandle,
        key: &[u8],
        output: *mut u8,
        capacity: usize,
        required: *mut usize,
    ) -> Status {
        if required.is_null() || key.is_empty() || key.len() > MAX_KEY_LEN {
            return INVALID_ARGUMENT;
        }
        if handle == INVALID_HANDLE {
            return INVALID_ARGUMENT;
        }
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(tx) = state.transactions.get(&handle) else {
            return NOT_FOUND;
        };
        let value = match tx.writes.get(key) {
            Some(Some(staged)) => Some(staged.as_slice()),
            Some(None) => None,
            None => tx.snapshot.get(key).map(Vec::as_slice),
        };
        let Some(bytes) = value else {
            // SAFETY: required was checked non-null above.
            unsafe { *required = 0 };
            return NOT_FOUND;
        };
        // SAFETY: required was checked non-null above.
        unsafe { *required = bytes.len() };
        if capacity < bytes.len() || (output.is_null() && !bytes.is_empty()) {
            return BUFFER_TOO_SMALL;
        }
        if !bytes.is_empty() {
            // SAFETY: caller advertised sufficient writable capacity.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
        }
        OK
    }

    pub(crate) fn put(&self, handle: PcHandle, key: &[u8], value: &[u8]) -> Status {
        if handle == INVALID_HANDLE
            || key.is_empty()
            || key.len() > MAX_KEY_LEN
            || value.len() > MAX_VALUE_LEN
        {
            return INVALID_ARGUMENT;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(tx) = state.transactions.get_mut(&handle) else {
            return NOT_FOUND;
        };
        if tx.mode != TxMode::Write {
            return DENIED;
        }
        tx.writes.insert(key.to_vec(), Some(value.to_vec()));
        OK
    }

    pub(crate) fn delete_key(&self, handle: PcHandle, key: &[u8]) -> Status {
        if handle == INVALID_HANDLE || key.is_empty() || key.len() > MAX_KEY_LEN {
            return INVALID_ARGUMENT;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(tx) = state.transactions.get_mut(&handle) else {
            return NOT_FOUND;
        };
        if tx.mode != TxMode::Write {
            return DENIED;
        }
        tx.writes.insert(key.to_vec(), None);
        OK
    }

    pub(crate) fn list_prefix(
        &self,
        handle: PcHandle,
        prefix: &[u8],
        visitor: KeyVisitorFn,
        user: *mut c_void,
    ) -> Status {
        if handle == INVALID_HANDLE || prefix.len() > MAX_KEY_LEN {
            return INVALID_ARGUMENT;
        }
        // Snapshot matching keys under the lock, then drop the lock before
        // invoking the plugin callback so re-entrant calls cannot deadlock.
        let keys: Vec<Vec<u8>> = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(tx) = state.transactions.get(&handle) else {
                return NOT_FOUND;
            };
            let mut matched = BTreeSet::new();
            for (key, _) in tx
                .snapshot
                .range(prefix.to_vec()..)
                .take_while(|(key, _)| key.starts_with(prefix))
            {
                if !matches!(tx.writes.get(key), Some(None)) {
                    matched.insert(key.clone());
                }
            }
            for (key, value) in tx
                .writes
                .range(prefix.to_vec()..)
                .take_while(|(key, _)| key.starts_with(prefix))
            {
                if value.is_some() {
                    matched.insert(key.clone());
                }
            }
            matched.into_iter().collect()
        };

        for key in &keys {
            let status = catch_plugin_status(|| {
                // SAFETY: borrowed key stays alive for the duration of the callback.
                unsafe { visitor(user, PcBytes::from_borrowed(key)) }
            });
            if status != OK {
                return status;
            }
        }
        OK
    }

    pub(crate) fn commit(&self, handle: PcHandle) -> Status {
        if handle == INVALID_HANDLE {
            return INVALID_ARGUMENT;
        }
        let (namespace, encoded, target_path, write_lock) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(tx) = state.transactions.remove(&handle) else {
                return NOT_FOUND;
            };
            if tx.mode == TxMode::Read {
                return OK;
            }
            if tx.writes.is_empty() {
                if let Some(ns) = state.namespaces.get_mut(&tx.namespace)
                    && ns.active_writer == Some(handle)
                {
                    ns.active_writer = None;
                }
                // Dropping `tx` releases `tx.write_lock`.
                return OK;
            }
            let mut next_map = (*tx.snapshot).clone();
            for (key, value) in tx.writes {
                match value {
                    Some(bytes) => {
                        next_map.insert(key, bytes);
                    }
                    None => {
                        next_map.remove(&key);
                    }
                }
            }
            let encoded = match encode_map(&next_map) {
                Ok(bytes) => bytes,
                Err(()) => {
                    if let Some(ns) = state.namespaces.get_mut(&tx.namespace)
                        && ns.active_writer == Some(handle)
                    {
                        ns.active_writer = None;
                    }
                    return ERROR;
                }
            };
            let target_path = self.namespace_path(&tx.namespace);
            let Some(write_lock) = tx.write_lock else {
                if let Some(ns) = state.namespaces.get_mut(&tx.namespace)
                    && ns.active_writer == Some(handle)
                {
                    ns.active_writer = None;
                }
                return ERROR;
            };
            // Keep `active_writer == Some(handle)` and `write_lock` held while
            // flushing and replacing on disk so no second writer in this or
            // another process can interleave.
            (tx.namespace, encoded, target_path, write_lock)
        };

        let disk_result = write_durable(
            &self.root,
            &namespace,
            &target_path,
            &encoded,
            &write_lock,
        );

        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(ns) = state.namespaces.get_mut(&namespace)
                && ns.active_writer == Some(handle)
            {
                ns.active_writer = None;
            }
        }
        // Release the OS writer lock only after atomic replacement and state
        // update have completed.
        drop(write_lock);
        if disk_result.is_ok() { OK } else { ERROR }
    }

    pub(crate) fn abort(&self, handle: PcHandle) -> Status {
        if handle == INVALID_HANDLE {
            return INVALID_ARGUMENT;
        }
        let dropped_tx = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(tx) = state.transactions.remove(&handle) else {
                return NOT_FOUND;
            };
            if tx.mode == TxMode::Write
                && let Some(ns) = state.namespaces.get_mut(&tx.namespace)
                && ns.active_writer == Some(handle)
            {
                ns.active_writer = None;
            }
            tx
        };
        drop(dropped_tx);
        OK
    }

    /// Permanently revokes storage for a draining or faulted generation and
    /// aborts all idle uncommitted transactions, immediately releasing their OS
    /// writer locks. Any `commit()` already performing disk replacement keeps
    /// its local lock until replacement completes, and any late `begin()`
    /// finishing disk I/O is rejected under the mutex and drops its lock.
    pub(crate) fn revoke(&self) {
        let drained: Vec<TransactionState> = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.revoked = true;
            let entries: Vec<(PcHandle, TransactionState)> = state.transactions.drain().collect();
            for (handle, tx) in &entries {
                if tx.mode == TxMode::Write
                    && let Some(ns) = state.namespaces.get_mut(&tx.namespace)
                    && ns.active_writer == Some(*handle)
                {
                    ns.active_writer = None;
                }
            }
            entries.into_iter().map(|(_, tx)| tx).collect()
        };
        drop(drained);
    }
}

fn valid_namespace(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAMESPACE_LEN
        && !name.starts_with(['.', '-'])
        && !name.ends_with(['.', '-'])
        && !name.contains("..")
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'.'
                || byte == b'-'
                || byte == b'_'
        })
}

fn create_exclusive_temp(root: &Path, namespace: &str) -> io::Result<(PathBuf, File)> {
    fs::create_dir_all(root)?;
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = root.join(format!("ns-{namespace}.kv.{pid}.{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temporary file",
    ))
}

fn write_durable(
    root: &Path,
    namespace: &str,
    target: &Path,
    bytes: &[u8],
    write_lock: &WriterLock,
) -> io::Result<()> {
    let (temp, mut file) = create_exclusive_temp(root, namespace)?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    drop(file);

    let _io_lock = write_lock.lock_io_exclusive().inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;

    let from: Vec<u16> = temp.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both paths are NUL-terminated UTF-16 strings.
    let replaced = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if replaced == 0 {
        let error = io::Error::last_os_error();
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

fn encode_map(map: &BTreeMap<Vec<u8>, Vec<u8>>) -> Result<Vec<u8>, ()> {
    let count = u32::try_from(map.len()).map_err(|_| ())?;
    let body_size = map
        .iter()
        .try_fold(0usize, |acc, (k, v)| {
            acc.checked_add(8)?.checked_add(k.len())?.checked_add(v.len())
        })
        .ok_or(())?;
    let total_size = HEADER_SIZE.checked_add(body_size).ok_or(())?;
    if total_size > MAX_NAMESPACE_BYTES {
        return Err(());
    }
    let mut buffer = Vec::with_capacity(total_size);
    buffer.extend_from_slice(&MAGIC);
    buffer.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    buffer.extend_from_slice(&count.to_le_bytes());
    buffer.extend_from_slice(&0u32.to_le_bytes()); // checksum placeholder

    for (key, value) in map {
        let key_len = u32::try_from(key.len()).map_err(|_| ())?;
        let val_len = u32::try_from(value.len()).map_err(|_| ())?;
        buffer.extend_from_slice(&key_len.to_le_bytes());
        buffer.extend_from_slice(&val_len.to_le_bytes());
        buffer.extend_from_slice(key);
        buffer.extend_from_slice(value);
    }

    let checksum = crc32(&[&buffer[4..12], &buffer[HEADER_SIZE..]]);
    buffer[12..16].copy_from_slice(&checksum.to_le_bytes());
    Ok(buffer)
}

fn load_file(path: &Path) -> io::Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    if file.metadata()?.len() > MAX_NAMESPACE_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kv store exceeds namespace size limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take((MAX_NAMESPACE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_NAMESPACE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kv store exceeds namespace size limit",
        ));
    }
    decode_map(&bytes).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "corrupt kv store"))
}

fn decode_map(bytes: &[u8]) -> Option<BTreeMap<Vec<u8>, Vec<u8>>> {
    if bytes.len() < HEADER_SIZE || bytes.len() > MAX_NAMESPACE_BYTES || bytes[..4] != MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if version != FORMAT_VERSION {
        return None;
    }
    let count = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    let stored_crc = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    let computed_crc = crc32(&[&bytes[4..12], &bytes[HEADER_SIZE..]]);
    if stored_crc != computed_crc {
        return None;
    }
    let mut cursor = HEADER_SIZE;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        let key_len = u32::from_le_bytes(bytes.get(cursor..cursor + 4)?.try_into().ok()?) as usize;
        let val_len =
            u32::from_le_bytes(bytes.get(cursor + 4..cursor + 8)?.try_into().ok()?) as usize;
        cursor += 8;
        if key_len == 0 || key_len > MAX_KEY_LEN || val_len > MAX_VALUE_LEN {
            return None;
        }
        let key = bytes.get(cursor..cursor + key_len)?.to_vec();
        cursor += key_len;
        let value = bytes.get(cursor..cursor + val_len)?.to_vec();
        cursor += val_len;
        map.insert(key, value);
    }
    (cursor == bytes.len()).then_some(map)
}

/// IEEE 802.3 CRC-32 over one or more slices, to detect torn or corrupt files.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoncord_phoenix_api::{CANCELLED, PLUGIN_PANICKED};
    use std::{thread, time::Duration};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "protoncord-storage-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn get_bytes(
        storage: &PluginStorage,
        tx: PcHandle,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, Status> {
        let mut required = 0usize;
        let first = storage.get(tx, key, std::ptr::null_mut(), 0, &mut required);
        if first == NOT_FOUND {
            return Ok(None);
        }
        if first == OK && required == 0 {
            return Ok(Some(Vec::new()));
        }
        assert_eq!(first, BUFFER_TOO_SMALL);
        let mut buf = vec![0u8; required];
        let status = storage.get(tx, key, buf.as_mut_ptr(), buf.len(), &mut required);
        if status != OK {
            return Err(status);
        }
        buf.truncate(required);
        Ok(Some(buf))
    }

    fn list_keys(storage: &PluginStorage, tx: PcHandle, prefix: &[u8]) -> Vec<Vec<u8>> {
        unsafe extern "C" fn collect(user: *mut c_void, key: PcBytes) -> Status {
            // SAFETY: test passes a valid Vec and storage borrows key.
            let list = unsafe { &mut *user.cast::<Vec<Vec<u8>>>() };
            let bytes = unsafe { key.as_slice() }.unwrap();
            list.push(bytes.to_vec());
            OK
        }
        let mut keys = Vec::new();
        assert_eq!(
            storage.list_prefix(tx, prefix, collect, (&raw mut keys).cast()),
            OK
        );
        keys
    }

    #[test]
    fn commit_persists_durably_and_lists_prefix() {
        let dir = TempDir::new("commit");
        let storage = PluginStorage::new(dir.0.clone());

        let tx = storage.begin("default", TX_WRITE).unwrap();
        assert_eq!(storage.put(tx, b"user:1", b"alice"), OK);
        assert_eq!(storage.put(tx, b"user:2", b"bob"), OK);
        assert_eq!(storage.put(tx, b"meta:empty", b""), OK);
        assert_eq!(storage.put(tx, b"user:temp", b"gone"), OK);
        assert_eq!(storage.delete_key(tx, b"user:temp"), OK);

        // Read-your-own-writes and prefix scan before commit.
        assert_eq!(get_bytes(&storage, tx, b"user:1"), Ok(Some(b"alice".to_vec())));
        assert_eq!(get_bytes(&storage, tx, b"user:temp"), Ok(None));
        assert_eq!(get_bytes(&storage, tx, b"meta:empty"), Ok(Some(Vec::new())));
        assert_eq!(
            list_keys(&storage, tx, b"user:"),
            vec![b"user:1".to_vec(), b"user:2".to_vec()]
        );

        // Concurrent reader still sees empty committed state before commit.
        let reader = storage.begin("default", TX_READ).unwrap();
        assert_eq!(get_bytes(&storage, reader, b"user:1"), Ok(None));
        assert_eq!(storage.abort(reader), OK);

        assert_eq!(storage.commit(tx), OK);

        // Reopen from disk to prove durable commit and no leftover temp files.
        let reopened = PluginStorage::new(dir.0.clone());
        let rtx = reopened.begin("default", TX_READ).unwrap();
        assert_eq!(get_bytes(&reopened, rtx, b"user:1"), Ok(Some(b"alice".to_vec())));
        assert_eq!(get_bytes(&reopened, rtx, b"user:2"), Ok(Some(b"bob".to_vec())));
        assert_eq!(get_bytes(&reopened, rtx, b"meta:empty"), Ok(Some(Vec::new())));
        assert_eq!(get_bytes(&reopened, rtx, b"user:temp"), Ok(None));
        assert_eq!(
            list_keys(&reopened, rtx, b""),
            vec![b"meta:empty".to_vec(), b"user:1".to_vec(), b"user:2".to_vec()]
        );
        assert_eq!(reopened.abort(rtx), OK);

        let leftovers: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn abort_rolls_back_all_staged_changes() {
        let dir = TempDir::new("abort");
        let storage = PluginStorage::new(dir.0.clone());

        let tx1 = storage.begin("account.1", TX_WRITE).unwrap();
        assert_eq!(storage.put(tx1, b"k", b"v1"), OK);
        assert_eq!(storage.commit(tx1), OK);

        let tx2 = storage.begin("account.1", TX_WRITE).unwrap();
        assert_eq!(storage.put(tx2, b"k", b"v2"), OK);
        assert_eq!(storage.put(tx2, b"new", b"value"), OK);
        assert_eq!(storage.delete_key(tx2, b"k"), OK);
        assert_eq!(storage.abort(tx2), OK);

        let reopened = PluginStorage::new(dir.0.clone());
        let rtx = reopened.begin("account.1", TX_READ).unwrap();
        assert_eq!(get_bytes(&reopened, rtx, b"k"), Ok(Some(b"v1".to_vec())));
        assert_eq!(get_bytes(&reopened, rtx, b"new"), Ok(None));
        assert_eq!(reopened.abort(rtx), OK);
    }

    #[test]
    fn single_writer_and_read_only_and_validation_rules() {
        let dir = TempDir::new("writer");
        let storage = PluginStorage::new(dir.0.clone());

        for bad in ["", "../escape", ".hidden", "trail-", "UPPER", "a..b", "a/b"] {
            assert_eq!(storage.begin(bad, TX_WRITE), Err(INVALID_ARGUMENT), "{bad}");
        }

        let w1 = storage.begin("ns", TX_WRITE).unwrap();
        assert_eq!(storage.begin("ns", TX_WRITE), Err(CONFLICT));

        let r1 = storage.begin("ns", TX_READ).unwrap();
        assert_eq!(storage.put(r1, b"k", b"v"), DENIED);
        assert_eq!(storage.delete_key(r1, b"k"), DENIED);
        assert_eq!(storage.abort(r1), OK);

        // Different namespace has an independent writer lock.
        let other = storage.begin("other", TX_WRITE).unwrap();
        assert_eq!(storage.abort(other), OK);

        assert_eq!(storage.abort(w1), OK);
        let w2 = storage.begin("ns", TX_WRITE).unwrap();
        assert_eq!(storage.commit(w2), OK);
    }

    #[test]
    fn two_instances_enforce_os_lock_refresh_snapshots_and_prevent_lost_updates() {
        let dir = TempDir::new("multi-instance");
        let proc_a = PluginStorage::new(dir.0.clone());
        let proc_b = PluginStorage::new(dir.0.clone());

        // Seed cached state in both instances.
        let init = proc_a.begin("shared", TX_WRITE).unwrap();
        assert_eq!(proc_a.put(init, b"k0", b"seed"), OK);
        assert_eq!(proc_a.commit(init), OK);
        let prime_b = proc_b.begin("shared", TX_READ).unwrap();
        assert_eq!(get_bytes(&proc_b, prime_b, b"k0"), Ok(Some(b"seed".to_vec())));
        assert_eq!(proc_b.abort(prime_b), OK);

        // Instance A holds the OS writer lock; Instance B cannot begin a concurrent write.
        let wa = proc_a.begin("shared", TX_WRITE).unwrap();
        assert_eq!(proc_b.begin("shared", TX_WRITE), Err(CONFLICT));
        // Concurrent read in Instance B still succeeds while A's write tx is open.
        let rb_during = proc_b.begin("shared", TX_READ).unwrap();
        assert_eq!(get_bytes(&proc_b, rb_during, b"k0"), Ok(Some(b"seed".to_vec())));
        assert_eq!(proc_b.abort(rb_during), OK);

        assert_eq!(proc_a.put(wa, b"from_a", b"alpha"), OK);
        assert_eq!(proc_a.commit(wa), OK);

        // Instance B's new read transaction refreshes from disk (never stale).
        let rb_after = proc_b.begin("shared", TX_READ).unwrap();
        assert_eq!(
            get_bytes(&proc_b, rb_after, b"from_a"),
            Ok(Some(b"alpha".to_vec()))
        );
        assert_eq!(proc_b.abort(rb_after), OK);

        // Instance B's write transaction reloads A's commit so A's key is preserved.
        let wb = proc_b.begin("shared", TX_WRITE).unwrap();
        assert_eq!(proc_b.put(wb, b"from_b", b"beta"), OK);
        assert_eq!(proc_b.commit(wb), OK);

        // Both updates are present when read from Instance A.
        let ra = proc_a.begin("shared", TX_READ).unwrap();
        assert_eq!(get_bytes(&proc_a, ra, b"k0"), Ok(Some(b"seed".to_vec())));
        assert_eq!(
            get_bytes(&proc_a, ra, b"from_a"),
            Ok(Some(b"alpha".to_vec()))
        );
        assert_eq!(
            get_bytes(&proc_a, ra, b"from_b"),
            Ok(Some(b"beta".to_vec()))
        );
        assert_eq!(proc_a.abort(ra), OK);
    }

    #[test]
    fn concurrent_increments_across_two_instances_never_lose_updates() {
        let dir = TempDir::new("concurrent-multi");
        let root_a = dir.0.clone();
        let root_b = dir.0.clone();

        let worker = |root: PathBuf, iterations: u64| {
            thread::spawn(move || {
                let store = PluginStorage::new(root);
                for _ in 0..iterations {
                    loop {
                        match store.begin("counter", TX_WRITE) {
                            Ok(tx) => {
                                let current = get_bytes(&store, tx, b"n")
                                    .unwrap()
                                    .map_or(0u64, |b| u64::from_le_bytes(b.try_into().unwrap()));
                                assert_eq!(store.put(tx, b"n", &(current + 1).to_le_bytes()), OK);
                                assert_eq!(store.commit(tx), OK);
                                break;
                            }
                            Err(CONFLICT) => thread::yield_now(),
                            Err(other) => panic!("unexpected begin error {other}"),
                        }
                    }
                }
            })
        };

        let t1 = worker(root_a, 25);
        let t2 = worker(root_b, 25);
        t1.join().unwrap();
        t2.join().unwrap();

        let verify = PluginStorage::new(dir.0.clone());
        let rtx = verify.begin("counter", TX_READ).unwrap();
        let final_value = get_bytes(&verify, rtx, b"n")
            .unwrap()
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()));
        assert_eq!(final_value, Some(50));
        assert_eq!(verify.abort(rtx), OK);
    }

    #[test]
    fn aggregate_size_limit_and_exclusive_temp_files_are_enforced() {
        let dir = TempDir::new("limits");

        // Oversized file on disk is rejected before reading into memory.
        let oversized_path = dir.0.join("ns-huge.kv");
        {
            let file = File::create(&oversized_path).unwrap();
            file.set_len((MAX_NAMESPACE_BYTES + 1) as u64).unwrap();
        }
        let storage = PluginStorage::new(dir.0.clone());
        assert_eq!(storage.begin("huge", TX_READ), Err(ERROR));

        // Oversized map is rejected before allocating the encoded buffer.
        let mut map = BTreeMap::new();
        let chunk = vec![0xabu8; MAX_VALUE_LEN];
        for index in 0..5u8 {
            map.insert(vec![b'k', index], chunk.clone());
        }
        assert!(encode_map(&map).is_err());

        // Exclusive temp file creation skips a pre-existing file rather than clobbering it.
        let next_seq = NEXT_TEMP_SEQ.load(Ordering::Relaxed);
        let pre_existing = dir
            .0
            .join(format!("ns-excl.kv.{}.{next_seq}.tmp", std::process::id()));
        fs::write(&pre_existing, b"keep-me").unwrap();

        let tx = storage.begin("excl", TX_WRITE).unwrap();
        assert_eq!(storage.put(tx, b"a", b"1"), OK);
        assert_eq!(storage.commit(tx), OK);

        // Pre-existing sentinel file was NOT truncated or overwritten.
        assert_eq!(fs::read(&pre_existing).unwrap(), b"keep-me");
    }

    #[test]
    fn list_prefix_propagates_early_stop_and_panics_and_rejects_corrupt_files() {
        let dir = TempDir::new("corrupt");
        let storage = PluginStorage::new(dir.0.clone());
        let tx = storage.begin("items", TX_WRITE).unwrap();
        assert_eq!(storage.put(tx, b"p:1", b"a"), OK);
        assert_eq!(storage.put(tx, b"p:2", b"b"), OK);
        assert_eq!(storage.commit(tx), OK);

        unsafe extern "C" fn stop_first(user: *mut c_void, _key: PcBytes) -> Status {
            // SAFETY: test passes a valid usize counter.
            let count = unsafe { &mut *user.cast::<usize>() };
            *count += 1;
            CANCELLED
        }
        unsafe extern "C" fn panic_visitor(_user: *mut c_void, _key: PcBytes) -> Status {
            PLUGIN_PANICKED
        }

        let rtx = storage.begin("items", TX_READ).unwrap();
        let mut count = 0usize;
        assert_eq!(
            storage.list_prefix(rtx, b"p:", stop_first, (&raw mut count).cast()),
            CANCELLED
        );
        assert_eq!(count, 1);
        assert_eq!(
            storage.list_prefix(rtx, b"p:", panic_visitor, std::ptr::null_mut()),
            PLUGIN_PANICKED
        );
        assert_eq!(storage.abort(rtx), OK);

        // Flip a byte in the stored file and verify reopening fails rather than truncating.
        let file = dir.0.join("ns-items.kv");
        let mut data = fs::read(&file).unwrap();
        *data.last_mut().unwrap() ^= 0xff;
        fs::write(&file, data).unwrap();

        let reopened = PluginStorage::new(dir.0.clone());
        assert_eq!(reopened.begin("items", TX_READ), Err(ERROR));
    }

    #[test]
    fn revoke_releases_idle_writer_lock_and_rejects_new_transactions() {
        let dir = TempDir::new("revoke");
        let owner = PluginStorage::new(dir.0.clone());
        let peer = PluginStorage::new(dir.0.clone());

        let tx = owner.begin("shared", TX_WRITE).unwrap();
        assert_eq!(owner.put(tx, b"k", b"uncommitted"), OK);
        assert_eq!(peer.begin("shared", TX_WRITE), Err(CONFLICT));

        owner.revoke();
        assert_eq!(owner.begin("shared", TX_READ), Err(INVALID_STATE));
        assert_eq!(owner.begin("shared", TX_WRITE), Err(INVALID_STATE));
        assert_eq!(owner.commit(tx), NOT_FOUND);

        // Peer can acquire the writer lock immediately and sees no uncommitted data.
        let peer_tx = peer.begin("shared", TX_WRITE).unwrap();
        assert_eq!(get_bytes(&peer, peer_tx, b"k"), Ok(None));
        assert_eq!(peer.abort(peer_tx), OK);
    }

    const CHILD_DIR_ENV: &str = "PROTONCORD_TEST_STORAGE_CHILD_DIR";

    #[test]
    fn child_process_writer_lock_helper() {
        let Ok(dir) = std::env::var(CHILD_DIR_ENV) else {
            return;
        };
        let storage = PluginStorage::new(PathBuf::from(dir));
        let tx = storage.begin("crash", TX_WRITE).expect("child acquire write lock");
        assert_eq!(storage.put(tx, b"k", b"uncommitted-from-killed-child"), OK);
        println!("PROTONCORD_LOCKED");
        let _ = io::stdout().flush();
        loop {
            thread::sleep(Duration::from_secs(60));
        }
    }

    #[test]
    fn killed_child_process_releases_os_writer_lock_and_preserves_last_commit() {
        use std::{
            io::{BufRead, BufReader},
            process::{Command, Stdio},
        };

        let dir = TempDir::new("child-kill");
        let parent = PluginStorage::new(dir.0.clone());

        // Commit initial value before spawning the child writer process.
        let seed = parent.begin("crash", TX_WRITE).unwrap();
        assert_eq!(parent.put(seed, b"k", b"committed-v1"), OK);
        assert_eq!(parent.commit(seed), OK);

        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args([
                "--exact",
                "plugins::storage::tests::child_process_writer_lock_helper",
                "--nocapture",
            ])
            .env(CHILD_DIR_ENV, &dir.0)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child storage writer");

        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut locked = false;
        while reader.read_line(&mut line).unwrap() > 0 {
            if line.trim() == "PROTONCORD_LOCKED" {
                locked = true;
                break;
            }
            line.clear();
        }
        assert!(locked, "child process did not report acquiring writer lock");

        // While the child process is alive and holding byte 0, parent must get CONFLICT.
        assert_eq!(parent.begin("crash", TX_WRITE), Err(CONFLICT));

        // Hard-kill the child process without letting it run Drop or UnlockFileEx.
        child.kill().unwrap();
        let _ = child.wait();

        // Windows releases the byte-range lock on process termination; parent
        // acquires TX_WRITE, reloads the last durable commit, and can commit again.
        let tx = parent.begin("crash", TX_WRITE).unwrap();
        assert_eq!(
            get_bytes(&parent, tx, b"k"),
            Ok(Some(b"committed-v1".to_vec()))
        );
        assert_eq!(parent.put(tx, b"k", b"committed-v2"), OK);
        assert_eq!(parent.commit(tx), OK);

        let verify = PluginStorage::new(dir.0.clone());
        let rtx = verify.begin("crash", TX_READ).unwrap();
        assert_eq!(
            get_bytes(&verify, rtx, b"k"),
            Ok(Some(b"committed-v2".to_vec()))
        );
        assert_eq!(verify.abort(rtx), OK);
    }
}
