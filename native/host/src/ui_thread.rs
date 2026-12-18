//! Work the host runs on Phoenix's UI thread, between events: a private
//! message to Phoenix's main window runs each queued job from its window
//! procedure, outside any render or update, the way GPUI runs its own
//! foreground tasks.

use std::{
    collections::VecDeque,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::WindowsAndMessaging::{
        CallWindowProcW, GWLP_WNDPROC, PostMessageW, RegisterWindowMessageW, SetWindowLongPtrW, WNDPROC,
    },
};

/// What a job is given: nothing; it reads what it needs from Phoenix.
pub(crate) type Job = Box<dyn FnOnce() + Send>;

/// The most jobs waiting at once; past that, new ones are refused.
const MOST_WAITING: usize = 64;

static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
/// The window procedure this module's replaced, and the window it is on.
static PREVIOUS: AtomicUsize = AtomicUsize::new(0);
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static MESSAGE: OnceLock<u32> = OnceLock::new();

/// Queues `job` to run on Phoenix's UI thread soon. `Err` when Phoenix has
/// no main window yet or too many jobs are waiting.
pub(crate) fn post(job: Job) -> Result<(), &'static str> {
    let window = crate::window::handle();
    if window.is_null() {
        return Err("Phoenix has no window yet");
    }
    let message = *MESSAGE.get_or_init(|| {
        let name: Vec<u16> = "ProtonnCordUiJob\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name.
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    });
    if message == 0 {
        return Err("Windows gave no message for UI jobs");
    }
    {
        // The lock also keeps two first posts from subclassing twice.
        let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
        if jobs.len() >= MOST_WAITING {
            return Err("too many jobs are waiting for Phoenix's UI thread");
        }
        if WINDOW.load(Ordering::Acquire) != window as usize {
            // SAFETY: subclasses Phoenix's window; `procedure` passes every
            // other message to the procedure it replaced.
            let previous = unsafe { SetWindowLongPtrW(window, GWLP_WNDPROC, procedure as *const () as isize) };
            if previous == 0 || previous as usize == procedure as *const () as usize {
                return Err("Phoenix's window could not be subclassed");
            }
            PREVIOUS.store(previous as usize, Ordering::Release);
            WINDOW.store(window as usize, Ordering::Release);
        }
        jobs.push_back(job);
    }
    // SAFETY: posting to a live window of this process.
    unsafe { PostMessageW(window, message, 0, 0) };
    Ok(())
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if MESSAGE.get() == Some(&message) {
        loop {
            let job = JOBS.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
            let Some(job) = job else { break };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        }
        return 0;
    }
    if crate::test_input::drops(message) {
        let _ = std::panic::catch_unwind(|| crate::test_input::drop_step(window, wparam, lparam));
        return 0;
    }
    let previous = PREVIOUS.load(Ordering::Acquire);
    // SAFETY: the procedure this one replaced, with the message as received.
    unsafe { CallWindowProcW(std::mem::transmute::<usize, WNDPROC>(previous), window, message, wparam, lparam) }
}
