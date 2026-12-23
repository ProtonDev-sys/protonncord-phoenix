//! Work asked for often and done once: a page drawn again, or a list
//! saved, a moment after the first of many events that changed it. While
//! nothing happens nothing runs, as a timer would.

use protoncord_phoenix_api::{Host, Status, TaskHandle};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// One piece of work, and whether it is due. It takes the `tasks`
/// capability.
pub struct Soon {
    host: Host,
    delay: Duration,
    due: Arc<AtomicBool>,
}

impl Soon {
    pub fn new(host: Host, delay: Duration) -> Self {
        Self { host, delay, due: Arc::default() }
    }

    /// Does `work` after the delay, unless it is due already.
    pub fn ask(&self, work: impl FnOnce() + Send + 'static) {
        if self.due.swap(true, Ordering::AcqRel) {
            return;
        }
        let due = Arc::clone(&self.due);
        let asked: Result<TaskHandle, Status> = self.host.tasks().and_then(|tasks| {
            tasks.after(self.delay, move || {
                // What changes from here on needs the work again.
                due.store(false, Ordering::Release);
                work();
            })
        });
        match asked {
            Ok(task) => task.detach(),
            Err(_) => self.due.store(false, Ordering::Release),
        }
    }
}
