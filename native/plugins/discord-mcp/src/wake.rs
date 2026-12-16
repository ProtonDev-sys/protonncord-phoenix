//! What wakes the thread that answers tools: the tool server naming a
//! request in the `requests` folder, an event or a button press it should
//! act on, or the plugin stopping. In between it sleeps, so a Discord with
//! DiscordMCP switched on and no tool using it spends nothing on it. It
//! used to look at the folder every 60 ms, about 17 times a second all day.

use std::{os::windows::ffi::OsStrExt, path::Path, ptr::null, time::Duration};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0},
    Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_FILE_NAME, FindCloseChangeNotification, FindFirstChangeNotificationW,
        FindNextChangeNotification,
    },
    System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
};

/// An event the thread sleeps on, set to wake it.
pub struct Bell(HANDLE);

// SAFETY: an event handle may be set and waited on from any thread; it is
// closed once, when the bell is dropped.
unsafe impl Send for Bell {}
unsafe impl Sync for Bell {}

impl Bell {
    pub fn new() -> Option<Self> {
        // SAFETY: an unnamed auto-reset event, not set.
        let event = unsafe { CreateEventW(null(), 0, 0, null()) };
        (!event.is_null()).then_some(Self(event))
    }

    /// Wakes the thread, or keeps its next sleep from starting.
    pub fn ring(&self) {
        // SAFETY: the bell's own open event.
        unsafe { SetEvent(self.0) };
    }
}

impl Drop for Bell {
    fn drop(&mut self) {
        // SAFETY: opened by `new`, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// A folder in which a file being named, renamed or removed wakes the
/// thread.
pub struct Watch(HANDLE);

// SAFETY: used by the one thread that owns it.
unsafe impl Send for Watch {}

impl Watch {
    pub fn new(folder: &Path) -> Option<Self> {
        let path: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a NUL-terminated path; the handle is closed on drop.
        let handle = unsafe { FindFirstChangeNotificationW(path.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME) };
        (!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(Self(handle))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: opened by `new`, closed once.
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

/// Sleeps until `bell` rings, a file in `watch`'s folder is named, or
/// `timeout` passes (`None`: no timeout). A watch Windows stops keeping is
/// dropped, and the caller then looks on a timer instead.
pub fn sleep(bell: &Bell, watch: &mut Option<Watch>, timeout: Option<Duration>) {
    let millis = timeout.map_or(INFINITE, |timeout| u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1).min(INFINITE - 1));
    let handles: Vec<HANDLE> = [Some(bell.0), watch.as_ref().map(|watch| watch.0)].into_iter().flatten().collect();
    // SAFETY: open handles, as many as given.
    let woke = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, millis) };
    if woke == WAIT_OBJECT_0 + 1 {
        // Watched again before the folder is read, so a file named while it
        // is read wakes the next sleep.
        // SAFETY: the watch's own open handle.
        if let Some(found) = watch.as_ref()
            && unsafe { FindNextChangeNotification(found.0) } == 0
        {
            *watch = None;
        }
    } else if woke == WAIT_FAILED {
        // Not tried again at once, round and round.
        *watch = None;
        std::thread::sleep(Duration::from_millis(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_new_file_or_the_bell_wakes_the_sleep_and_nothing_else_does() {
        let folder = std::env::temp_dir().join(format!("protonncord-mcp-wake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let bell = Bell::new().unwrap();
        let mut watch = Watch::new(&folder);
        assert!(watch.is_some());

        let started = Instant::now();
        sleep(&bell, &mut watch, Some(Duration::from_millis(150)));
        assert!(started.elapsed() >= Duration::from_millis(140), "nothing happened, so it slept its time");
        assert!(watch.is_some());

        let writer = {
            let folder = folder.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::write(folder.join("1-request.json"), "{}").unwrap();
            })
        };
        let started = Instant::now();
        sleep(&bell, &mut watch, None);
        assert!(started.elapsed() < Duration::from_secs(5), "a file named in the folder wakes it");
        writer.join().unwrap();
        assert!(watch.is_some(), "and it keeps watching");

        bell.ring();
        let started = Instant::now();
        sleep(&bell, &mut watch, Some(Duration::from_secs(10)));
        assert!(started.elapsed() < Duration::from_secs(5), "a bell rung before the sleep keeps it from starting");

        drop(watch);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
