//! Looks at a Discord build before it is first started.
//!
//! A build's first start searches the whole of it for what ProtonnCord
//! needs, on Phoenix's main thread and before its window. But an update of
//! Discord lies on the disk for a while before it runs. So while Discord is
//! open, the build its launcher will start next is searched by a process of
//! its own, `protoncordw --prepare`, and what it finds is kept where that
//! build's first start looks. That start then checks it as any other does.
//! An update of ProtonnCord does the same for the Discord installed (see
//! [`crate::update`]).
//!
//! Nothing here is needed for anything to work: a build that was not looked
//! at ahead is searched when it starts.

use protoncord_hook::location;
use std::{
    os::windows::{ffi::{OsStrExt, OsStringExt}, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
    Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification, FindFirstChangeNotificationW,
        FindNextChangeNotification,
    },
    System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, INFINITE, WaitForSingleObject},
};

/// The argument that has the launcher look at a build.
const ARGUMENT: &str = "--prepare";
/// The launchers, by either name. They load this library only to look at a
/// build, and there is nothing in them for it to change.
const LAUNCHERS: [&str; 2] = ["protoncordw.exe", "protoncord.exe"];
/// How long after Discord started, and after its install state changed, the
/// next build is looked for: neither is slowed down, nor read half-written.
const SETTLE: Duration = Duration::from_secs(30);

/// Whether this process is a launcher, not a Phoenix.
pub(crate) fn in_launcher() -> bool {
    std::env::current_exe()
        .is_ok_and(|image| image.file_name().is_some_and(|name| LAUNCHERS.iter().any(|launcher| name.eq_ignore_ascii_case(launcher))))
}

/// Looks at the Phoenix executable whose path is the `length` characters at
/// `path`, and keeps what was found for its first start. For
/// `protoncordw --prepare`; returns 0 when that start has what it needs.
///
/// # Safety
/// `path` must point at `length` characters.
#[unsafe(no_mangle)]
unsafe extern "C" fn protoncord_prepare_build(path: *const u16, length: usize) -> u32 {
    // SAFETY: the caller's guarantee.
    let path = PathBuf::from(std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(path, length) }));
    let looked = std::panic::catch_unwind(|| crate::startup::look_at(&path));
    u32::from(!matches!(looked, Ok(Ok(()))))
}

/// Has the launcher beside `host` look at `phoenix`, and waits for it.
pub(crate) fn look(host: &Path, phoenix: &Path) -> Result<(), String> {
    let launcher = host.with_file_name(LAUNCHERS[0]);
    let status = Command::new(&launcher)
        .arg(ARGUMENT)
        .args([host, phoenix])
        .env("PROTONCORD_NO_UI", "1")
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .status()
        .map_err(|error| format!("cannot start {}: {error}", launcher.display()))?;
    if status.success() { Ok(()) } else { Err(format!("the launcher ended with {status}")) }
}

/// Tells when files of a folder change, from when it is made on: a change
/// while the last one is being looked into is not missed.
struct Changes(HANDLE);

impl Changes {
    fn of(folder: &Path) -> Option<Self> {
        let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the path ends with a zero.
        let handle = unsafe {
            FindFirstChangeNotificationW(wide.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE)
        };
        (handle != INVALID_HANDLE_VALUE).then_some(Self(handle))
    }

    /// Waits for the next change; `false` if that can no longer be told.
    fn wait(&self) -> bool {
        // SAFETY: the handle is open until this is dropped.
        unsafe { WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0 && FindNextChangeNotification(self.0) != 0 }
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        // SAFETY: the handle is this one's own.
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

/// Watches the install this Phoenix belongs to for the build that starts
/// next, on a thread of its own. The standalone build has no next one: its
/// updates replace the one folder it has.
pub(crate) fn watch() {
    let (Some(host), Ok(running)) = (crate::module_path(), std::env::current_exe()) else { return };
    let Some(root) = location::launcher_for(&running).and_then(|launcher| launcher.parent().map(Path::to_owned)) else { return };
    let _ = std::thread::Builder::new().name("protoncord-ahead".into()).stack_size(256 * 1024).spawn(move || {
        let changes = Changes::of(&root.join("install-state"));
        let mut looked = running;
        loop {
            std::thread::sleep(SETTLE);
            if let Some(next) = location::integrated_in(&root).filter(|next| *next != looked) {
                let version = location::integrated_version(&next).unwrap_or("the next build").to_owned();
                match look(&host, &next) {
                    Ok(()) => {
                        crate::log("startup", "INFO", &format!("Discord {version} was looked at ahead of its first start"));
                        looked = next;
                    }
                    // Its files may still be on their way: the next change
                    // has it looked at again.
                    Err(error) => crate::log("startup", "WARN", &format!("Discord {version} will be searched when it starts: {error}")),
                }
            }
            if !changes.as_ref().is_some_and(Changes::wait) {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::Changes;

    #[test]
    fn a_change_made_while_nobody_waits_is_told_on_the_next_wait() {
        let folder = std::env::temp_dir().join(format!("protoncord-changes-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let changes = Changes::of(&folder).unwrap();
        for round in ["first", "second", "third"] {
            std::fs::write(folder.join(round), round).unwrap();
            let waited = std::time::Instant::now();
            assert!(changes.wait(), "{round}");
            assert!(waited.elapsed() < std::time::Duration::from_secs(5), "{round}");
        }
        drop(changes);
        assert!(Changes::of(&folder.join("missing")).is_none());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
