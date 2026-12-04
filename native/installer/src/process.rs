//! Whether a program is running.

use std::{mem::size_of, path::Path};
use windows_sys::Win32::{
    Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        },
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
};

/// Whether any process is running the program at `program`.
pub fn running(program: &Path) -> bool {
    let Some(wanted) = program.file_name().map(|name| name.to_string_lossy().to_lowercase()) else {
        return false;
    };
    let whole = |path: &Path| {
        let text = path.canonicalize().unwrap_or_else(|_| path.to_owned()).to_string_lossy().to_lowercase();
        text.strip_prefix(r"\?\").map(str::to_owned).unwrap_or(text)
    };
    let expected = whole(program);
    // SAFETY: the snapshot and each process handle are checked and closed;
    // the entry and the path buffer are this function's own.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more && !found {
            let end = entry.szExeFile.iter().position(|&unit| unit == 0).unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase() == wanted {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
                if !process.is_null() {
                    let mut path = vec![0u16; 32_768];
                    let mut length = path.len() as u32;
                    if QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) != 0 {
                        found = whole(Path::new(&String::from_utf16_lossy(&path[..length as usize]))) == expected;
                    }
                    CloseHandle(process);
                }
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_running_only_from_where_it_is() {
        let own = std::env::current_exe().unwrap();
        assert!(running(&own));
        assert!(!running(&std::env::temp_dir().join(own.file_name().unwrap())));
        assert!(!running(Path::new(r"C:\no such folder\Discord.exe")));
    }
}
