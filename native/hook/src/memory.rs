//! Reads of memory that another thread may free at any moment.

use std::ffi::c_void;
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess,
};

/// Copies `len` bytes at `address`, or `None` if any of them is unmapped.
pub fn read(address: usize, len: usize) -> Option<Vec<u8>> {
    let mut buffer = vec![0u8; len];
    let mut copied = 0;
    // SAFETY: ReadProcessMemory validates the source range and fails instead
    // of faulting; the destination is an owned buffer of `len` bytes.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            buffer.as_mut_ptr().cast(),
            len,
            &mut copied,
        )
    };
    (ok != 0 && copied == len).then_some(buffer)
}

/// Reads one pointer-sized word at `address`.
pub fn read_usize(address: usize) -> Option<usize> {
    let mut word = 0usize;
    let mut copied = 0;
    // SAFETY: as in `read`, into a local word.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            (&raw mut word).cast(),
            size_of::<usize>(),
            &mut copied,
        )
    };
    (ok != 0 && copied == size_of::<usize>()).then_some(word)
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_live_memory_and_rejects_unmapped() {
        let value = 0x1234_5678usize;
        assert_eq!(super::read_usize(&raw const value as usize), Some(value));
        assert_eq!(super::read(0x10, 8), None);
    }
}
