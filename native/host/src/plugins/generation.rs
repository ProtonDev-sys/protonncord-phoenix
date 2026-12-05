//! Per-instance registration ownership and hot-unload drain coordination.
//!
//! Every registration or async operation created by a plugin belongs to its
//! [`Generation`]. Unloading tombstones the generation so no new calls or
//! callbacks are admitted, then waits for in-flight work and teardown
//! destructors to drain before the host runs `stop`, `destroy`, and
//! `FreeLibrary`.
//!
//! Queued teardown cleanups (`queued_cleanup`) are tracked separately from
//! already-started callbacks and destructors (`in_flight`) so the host can
//! distinguish pending queue work from started-and-stalled plugin code.

use protoncord_phoenix_api::{ERROR, PLUGIN_PANICKED, Status};
use std::{
    any::Any,
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Normal operation: new calls, registrations, and callbacks are admitted.
    Active,
    /// Unload or replacement started: new admissions are rejected while
    /// in-flight work drains.
    Draining,
    /// Drain, stop, destroy, or a lifecycle call faulted or timed out: the
    /// plugin DLL stays pinned until process exit.
    Faulted,
}

/// Counts remaining when [`Generation::wait_drained`] times out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrainTimeout {
    /// Callbacks and teardown destructors that have already started running in
    /// plugin code and did not finish before the deadline.
    pub(crate) in_flight: usize,
    /// Teardown destructors still waiting in the teardown queue that never
    /// started running before the deadline.
    pub(crate) queued_cleanup: usize,
}

impl fmt::Display for DrainTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.in_flight, self.queued_cleanup) {
            (running, 0) => write!(f, "{running} started in-flight operation(s)"),
            (0, queued) => write!(f, "{queued} queued cleanup(s) that never started"),
            (running, queued) => write!(
                f,
                "{running} started in-flight operation(s) and {queued} queued cleanup(s)"
            ),
        }
    }
}

struct State {
    phase: Phase,
    active_callbacks: usize,
    active_cleanups: usize,
    queued_cleanup: usize,
    completed_cleanups: u64,
    last_cleanup_completed_at: Option<Instant>,
}

impl State {
    fn in_flight(&self) -> usize {
        self.active_callbacks + self.active_cleanups
    }

    fn is_drained(&self) -> bool {
        self.active_callbacks == 0 && self.active_cleanups == 0 && self.queued_cleanup == 0
    }
}

/// Ownership token shared by a loaded plugin instance and all registrations it
/// makes.
pub(crate) struct Generation {
    id: u64,
    state: Mutex<State>,
    drained: Condvar,
}

impl Generation {
    pub(crate) fn new() -> Arc<Self> {
        let id = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        Arc::new(Self {
            id,
            state: Mutex::new(State {
                phase: Phase::Active,
                active_callbacks: 0,
                active_cleanups: 0,
                queued_cleanup: 0,
                completed_cleanups: 0,
                last_cleanup_completed_at: None,
            }),
            drained: Condvar::new(),
        })
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn phase(&self) -> Phase {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .phase
    }

    pub(crate) fn is_active(&self) -> bool {
        self.phase() == Phase::Active
    }

    /// Admits one in-flight call or plugin callback if this generation is still
    /// active. Returns `None` once unloading has begun.
    pub(crate) fn try_enter(self: &Arc<Self>) -> Option<InFlightGuard> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.phase != Phase::Active {
            return None;
        }
        state.active_callbacks += 1;
        Some(InFlightGuard {
            generation: Arc::clone(self),
            is_cleanup: false,
        })
    }

    /// Tracks a teardown cleanup callback that has been queued for reserved
    /// teardown capacity but has not yet started executing plugin code.
    pub(crate) fn queue_cleanup(self: &Arc<Self>) -> QueuedCleanupGuard {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.queued_cleanup += 1;
        QueuedCleanupGuard {
            generation: Arc::clone(self),
            active: true,
        }
    }

    /// Tombstones this generation so no new calls or callbacks are admitted.
    pub(crate) fn begin_drain(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.phase == Phase::Active {
            state.phase = Phase::Draining;
        }
        if state.is_drained() {
            self.drained.notify_all();
        }
    }

    /// Marks this generation permanently faulted (e.g. after a failed or hung
    /// lifecycle call) so its DLL remains pinned until process exit.
    pub(crate) fn mark_faulted(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.phase = Phase::Faulted;
        self.drained.notify_all();
    }

    /// Waits up to `timeout` for all started executions and queued cleanups to
    /// finish.
    ///
    /// While no normal callbacks remain active (`active_callbacks == 0`) and
    /// teardown cleanups are actively completing (`completed_cleanups`
    /// advancing), the stall window advances from the most recent completion
    /// (up to an overall hard cap) so a burst of quick destructors does not
    /// falsely fault a healthy plugin. On timeout, marks the generation
    /// [`Phase::Faulted`] and returns the remaining started vs queued counts so
    /// the host keeps the DLL pinned.
    pub(crate) fn wait_drained(&self, timeout: Duration) -> Result<(), DrainTimeout> {
        let start = Instant::now();
        let mut stall_deadline = start + timeout;
        let hard_deadline = start + timeout.saturating_mul(4).max(timeout);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut last_completed = state.completed_cleanups;

        while !state.is_drained() {
            let current = Instant::now();
            if state.active_callbacks == 0 && state.completed_cleanups > last_completed {
                last_completed = state.completed_cleanups;
                let anchor = state.last_cleanup_completed_at.unwrap_or(current);
                stall_deadline = (anchor + timeout).min(hard_deadline);
            }
            let Some(remaining) = stall_deadline.checked_duration_since(current) else {
                state.phase = Phase::Faulted;
                return Err(DrainTimeout {
                    in_flight: state.in_flight(),
                    queued_cleanup: state.queued_cleanup,
                });
            };
            let (guard, result) = self
                .drained
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if state.is_drained() {
                return Ok(());
            }
            if result.timed_out() {
                let after = Instant::now();
                if state.active_callbacks == 0
                    && state.completed_cleanups > last_completed
                    && after < hard_deadline
                {
                    last_completed = state.completed_cleanups;
                    let anchor = state.last_cleanup_completed_at.unwrap_or(after);
                    let next_deadline = (anchor + timeout).min(hard_deadline);
                    if next_deadline > after {
                        stall_deadline = next_deadline;
                        continue;
                    }
                }
                state.phase = Phase::Faulted;
                return Err(DrainTimeout {
                    in_flight: state.in_flight(),
                    queued_cleanup: state.queued_cleanup,
                });
            }
        }
        Ok(())
    }
}

/// Counts one active call, callback, or started destructor against a
/// [`Generation`].
pub(crate) struct InFlightGuard {
    generation: Arc<Generation>,
    is_cleanup: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut state = self
            .generation
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.is_cleanup {
            state.active_cleanups = state.active_cleanups.saturating_sub(1);
            state.completed_cleanups = state.completed_cleanups.saturating_add(1);
            state.last_cleanup_completed_at = Some(Instant::now());
        } else {
            state.active_callbacks = state.active_callbacks.saturating_sub(1);
        }
        if state.phase != Phase::Active && state.is_drained() {
            self.generation.drained.notify_all();
        }
    }
}

/// Counts one queued-but-not-yet-started teardown destructor against a
/// [`Generation`]. Calling [`QueuedCleanupGuard::start`] atomically promotes it
/// into an [`InFlightGuard`] immediately before running plugin code.
pub(crate) struct QueuedCleanupGuard {
    generation: Arc<Generation>,
    active: bool,
}

impl QueuedCleanupGuard {
    /// Transitions this cleanup from queued to started (`active_cleanups`).
    pub(crate) fn start(mut self) -> InFlightGuard {
        self.active = false;
        let mut state = self
            .generation
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.queued_cleanup = state.queued_cleanup.saturating_sub(1);
        state.active_cleanups += 1;
        InFlightGuard {
            generation: Arc::clone(&self.generation),
            is_cleanup: true,
        }
    }
}

impl Drop for QueuedCleanupGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut state = self
            .generation
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.queued_cleanup = state.queued_cleanup.saturating_sub(1);
        if state.phase != Phase::Active && state.is_drained() {
            self.generation.drained.notify_all();
        }
    }
}

fn dispose_panic_payload(payload: Box<dyn Any + Send>) {
    if let Err(nested) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
        std::mem::forget(nested);
    }
}

/// Runs `call` inside a panic boundary and disposes of any caught panic
/// payload under containment so a panicking payload `Drop` never unwinds
/// across FFI.
pub(crate) fn catch_boundary<T>(call: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(value) => Some(value),
        Err(payload) => {
            dispose_panic_payload(payload);
            None
        }
    }
}

/// Guards a host `extern "C"` entry point so a host panic never unwinds across
/// the C ABI into a plugin.
pub(crate) fn catch_host_status(call: impl FnOnce() -> Status) -> Status {
    catch_boundary(call).unwrap_or(ERROR)
}

/// Guards a status-returning call into plugin code.
pub(crate) fn catch_plugin_status(call: impl FnOnce() -> Status) -> Status {
    catch_boundary(call).unwrap_or(PLUGIN_PANICKED)
}

/// Guards a void call into plugin code, returning `false` if it panicked.
pub(crate) fn catch_plugin_void(call: impl FnOnce()) -> bool {
    catch_boundary(call).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn drain_blocks_new_admissions_and_waits_for_in_flight() {
        let generation = Generation::new();
        let guard = generation.try_enter().expect("active admits entry");
        generation.begin_drain();
        assert!(generation.try_enter().is_none());

        let waiter = Arc::clone(&generation);
        let handle = thread::spawn(move || waiter.wait_drained(Duration::from_secs(2)));
        thread::sleep(Duration::from_millis(30));
        drop(guard);

        assert_eq!(handle.join().unwrap(), Ok(()));
        assert_eq!(generation.phase(), Phase::Draining);
    }

    #[test]
    fn drain_timeout_distinguishes_started_in_flight_from_queued_cleanup() {
        let started_gen = Generation::new();
        let _stuck = started_gen.try_enter().expect("active admits entry");
        started_gen.begin_drain();
        assert_eq!(
            started_gen.wait_drained(Duration::from_millis(40)),
            Err(DrainTimeout {
                in_flight: 1,
                queued_cleanup: 0,
            })
        );
        assert_eq!(started_gen.phase(), Phase::Faulted);

        let queued_gen = Generation::new();
        let queued_guard = queued_gen.queue_cleanup();
        queued_gen.begin_drain();
        assert_eq!(
            queued_gen.wait_drained(Duration::from_millis(40)),
            Err(DrainTimeout {
                in_flight: 0,
                queued_cleanup: 1,
            })
        );
        assert_eq!(queued_gen.phase(), Phase::Faulted);
        drop(queued_guard);

        // Promoting a queued cleanup moves it from queued_cleanup to in_flight.
        let promoted_gen = Generation::new();
        let queued = promoted_gen.queue_cleanup();
        let started = queued.start();
        promoted_gen.begin_drain();
        assert_eq!(
            promoted_gen.wait_drained(Duration::from_millis(40)),
            Err(DrainTimeout {
                in_flight: 1,
                queued_cleanup: 0,
            })
        );
        drop(started);
    }

    #[test]
    fn catch_boundary_contains_panicking_payload_drop() {
        struct DropBomb;
        impl Drop for DropBomb {
            fn drop(&mut self) {
                panic!("payload drop panicked");
            }
        }
        assert_eq!(
            catch_plugin_status(|| std::panic::panic_any(DropBomb)),
            PLUGIN_PANICKED
        );
        assert_eq!(catch_host_status(|| std::panic::panic_any(DropBomb)), ERROR);
        assert!(!catch_plugin_void(|| std::panic::panic_any(DropBomb)));
    }

    #[test]
    fn progressing_cleanups_extend_stall_window_without_faulting() {
        let generation = Generation::new();
        let mut queued: Vec<_> = (0..6).map(|_| generation.queue_cleanup()).collect();
        generation.begin_drain();

        // Simulate two teardown workers continuously keeping `active_cleanups > 0`
        // while completing cleanups every 100ms over ~300ms (> 200ms stall
        // timeout, < 800ms hard deadline). The margins leave room for a busy
        // machine: a 25ms step against a 45ms timeout failed under load.
        let driver = thread::spawn(move || {
            while !queued.is_empty() {
                let first = queued.remove(0).start();
                let second = (!queued.is_empty()).then(|| queued.remove(0).start());
                thread::sleep(Duration::from_millis(100));
                drop(first);
                drop(second);
            }
        });

        assert_eq!(generation.wait_drained(Duration::from_millis(200)), Ok(()));
        assert_eq!(generation.phase(), Phase::Draining);
        driver.join().unwrap();
    }
}
