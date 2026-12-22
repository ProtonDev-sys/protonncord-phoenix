//! `protoncord.tasks` v1: cancellable worker pool and monotonic timers owned by
//! a plugin's [`Generation`].
//!
//! Threads start lazily on the first registration so Phoenix startup pays zero
//! cost. Every task and timer checks its generation before starting, runs its
//! optional `drop_user` destructor exactly once after callbacks finish, and is
//! revoked and drained before the plugin DLL is unloaded.
//!
//! Revoked/cancelled `drop_user` destructors run on dedicated teardown capacity
//! outside the normal worker queue so another plugin's busy normal workers can
//! never delay or fault a healthy plugin's drain.
//!
//! A task may block for long (a program run, a dialog the user has open), so
//! when every worker is busy a new task gets a worker of its own, up to
//! [`MAX_WORKERS`]: one plugin's long task never holds up another's.

use super::generation::{
    Generation, QueuedCleanupGuard, catch_plugin_status, catch_plugin_void,
};
use crate::Logger;
use protoncord_phoenix_api::{
    DropFn, INVALID_ARGUMENT, INVALID_OP, INVALID_STATE, LANE_EVENTS, LANE_UI, LANE_WORKER,
    NOT_FOUND, OK, PLUGIN_PANICKED, PcOp, Status, TIMER_SPEC_VERSION, TaskFn, TimerSpecV1,
    UNSUPPORTED,
};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, VecDeque},
    ffi::c_void,
    mem::size_of,
    sync::{Arc, Condvar, LazyLock, Mutex, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const DEFAULT_WORKERS: usize = 2;
/// The most workers there are at once, the extra ones included.
const MAX_WORKERS: usize = 64;
const TEARDOWN_WORKERS: usize = 1;
/// Maximum total teardown threads (base + on-demand overflow if another
/// plugin's `drop_user` stalls a teardown thread).
const MAX_TEARDOWN_WORKERS: usize = 16;
const OVERFLOW_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound on timer delays and intervals (one year), avoiding Instant
/// arithmetic overflow on Windows.
const MAX_TIMER_MS: u64 = 365 * 24 * 60 * 60 * 1_000;

static GLOBAL: LazyLock<TaskScheduler> = LazyLock::new(|| TaskScheduler::new(DEFAULT_WORKERS));

struct DropItem {
    queued: QueuedCleanupGuard,
    drop_user: DropFn,
    user: usize,
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct TimerFire {
    deadline: Instant,
    op: PcOp,
    sequence: u64,
}

struct OpEntry {
    generation: Arc<Generation>,
    plugin_id: String,
    logger: Option<Arc<Logger>>,
    callback: TaskFn,
    drop_user: Option<DropFn>,
    user: usize,
    interval: Option<Duration>,
    running: bool,
    cancelled: bool,
    timer_sequence: u64,
}

struct SchedulerState {
    shutdown: bool,
    next_op: PcOp,
    ops: HashMap<PcOp, OpEntry>,
    work_queue: VecDeque<PcOp>,
    drop_queue: VecDeque<DropItem>,
    teardown_workers: usize,
    busy_teardown_workers: usize,
    /// The workers there are, and those running a task.
    workers: usize,
    busy_workers: usize,
    timers: BinaryHeap<Reverse<TimerFire>>,
}

struct SchedulerInner {
    state: Mutex<SchedulerState>,
    work_ready: Condvar,
    drop_ready: Condvar,
    timer_ready: Condvar,
}

/// Worker pool and timer dispatcher shared by loaded plugins.
pub(crate) struct TaskScheduler {
    worker_count: usize,
    inner: Arc<SchedulerInner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl TaskScheduler {
    pub(crate) fn global() -> &'static Self {
        &GLOBAL
    }

    pub(crate) fn new(worker_count: usize) -> Self {
        Self {
            worker_count: worker_count.max(1),
            inner: Arc::new(SchedulerInner {
                state: Mutex::new(SchedulerState {
                    shutdown: false,
                    next_op: 1,
                    ops: HashMap::new(),
                    work_queue: VecDeque::new(),
                    drop_queue: VecDeque::new(),
                    teardown_workers: 0,
                    busy_teardown_workers: 0,
                    workers: 0,
                    busy_workers: 0,
                    timers: BinaryHeap::new(),
                }),
                work_ready: Condvar::new(),
                drop_ready: Condvar::new(),
                timer_ready: Condvar::new(),
            }),
            threads: Mutex::new(Vec::new()),
        }
    }

    fn ensure_started(&self) -> Result<(), Status> {
        let mut threads = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
        if !threads.is_empty() {
            return Ok(());
        }
        let timer_inner = Arc::clone(&self.inner);
        let timer = thread::Builder::new()
            .name("protoncord-timers".into())
            .stack_size(128 * 1024)
            .spawn(move || timer_loop(timer_inner))
            .map_err(|_| protoncord_phoenix_api::ERROR)?;
        threads.push(timer);

        for index in 0..self.worker_count {
            let worker_inner = Arc::clone(&self.inner);
            let worker = thread::Builder::new()
                .name(format!("protoncord-worker-{index}"))
                .stack_size(256 * 1024)
                .spawn(move || worker_loop(worker_inner, false))
                .map_err(|_| protoncord_phoenix_api::ERROR)?;
            threads.push(worker);
            self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).workers += 1;
        }

        let mut spawned_teardown = 0usize;
        for index in 0..TEARDOWN_WORKERS {
            let teardown_inner = Arc::clone(&self.inner);
            let teardown = thread::Builder::new()
                .name(format!("protoncord-teardown-{index}"))
                .stack_size(256 * 1024)
                .spawn(move || teardown_loop(teardown_inner, false))
                .map_err(|_| protoncord_phoenix_api::ERROR)?;
            threads.push(teardown);
            spawned_teardown += 1;
        }
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .teardown_workers += spawned_teardown;
        Ok(())
    }

    pub(crate) fn spawn(
        &self,
        generation: &Arc<Generation>,
        plugin_id: &str,
        logger: Option<&Arc<Logger>>,
        lane: u32,
        callback: TaskFn,
        drop_user: Option<DropFn>,
        user: *mut c_void,
    ) -> Result<PcOp, Status> {
        validate_lane(lane)?;
        if !generation.is_active() {
            return Err(INVALID_STATE);
        }
        self.ensure_started()?;

        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Re-check under the scheduler lock so registration is strictly ordered
        // with `begin_drain()` + `revoke_generation()`.
        if state.shutdown || !generation.is_active() {
            return Err(INVALID_STATE);
        }
        let op = allocate_op(&mut state);
        state.ops.insert(
            op,
            OpEntry {
                generation: Arc::clone(generation),
                plugin_id: plugin_id.to_owned(),
                logger: logger.cloned(),
                callback,
                drop_user,
                user: user as usize,
                interval: None,
                running: false,
                cancelled: false,
                timer_sequence: 0,
            },
        );
        queue_work(&self.inner, &mut state, op);
        Ok(op)
    }

    /// Validates a raw plugin-supplied [`TimerSpecV1`] prefix before reading
    /// the full record and registers the timer.
    ///
    /// # Safety
    /// If non-null, `spec` must be readable for at least its 4-byte
    /// `struct_size` prefix (and for `struct_size` bytes when valid).
    pub(crate) unsafe fn timer_raw(
        &self,
        generation: &Arc<Generation>,
        plugin_id: &str,
        logger: Option<&Arc<Logger>>,
        spec: *const TimerSpecV1,
        callback: TaskFn,
        drop_user: Option<DropFn>,
        user: *mut c_void,
    ) -> Result<PcOp, Status> {
        // SAFETY: validated prefix-first by `read_timer_spec`.
        let validated = unsafe { read_timer_spec(spec) }?;
        self.timer(
            generation,
            plugin_id,
            logger,
            &validated,
            callback,
            drop_user,
            user,
        )
    }

    pub(crate) fn timer(
        &self,
        generation: &Arc<Generation>,
        plugin_id: &str,
        logger: Option<&Arc<Logger>>,
        spec: &TimerSpecV1,
        callback: TaskFn,
        drop_user: Option<DropFn>,
        user: *mut c_void,
    ) -> Result<PcOp, Status> {
        if spec.struct_size < size_of::<TimerSpecV1>() as u32
            || spec.version != TIMER_SPEC_VERSION
            || spec.flags != 0
            || spec.delay_ms > MAX_TIMER_MS
            || spec.interval_ms > MAX_TIMER_MS
        {
            return Err(INVALID_ARGUMENT);
        }
        validate_lane(spec.lane)?;
        let delay = Duration::from_millis(spec.delay_ms);
        let interval = (spec.interval_ms > 0).then(|| Duration::from_millis(spec.interval_ms));
        let deadline = Instant::now().checked_add(delay).ok_or(INVALID_ARGUMENT)?;

        if !generation.is_active() {
            return Err(INVALID_STATE);
        }
        self.ensure_started()?;

        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.shutdown || !generation.is_active() {
            return Err(INVALID_STATE);
        }
        let op = allocate_op(&mut state);
        let sequence = 1;
        state.ops.insert(
            op,
            OpEntry {
                generation: Arc::clone(generation),
                plugin_id: plugin_id.to_owned(),
                logger: logger.cloned(),
                callback,
                drop_user,
                user: user as usize,
                interval,
                running: false,
                cancelled: false,
                timer_sequence: sequence,
            },
        );
        if delay.is_zero() {
            queue_work(&self.inner, &mut state, op);
        } else {
            state.timers.push(Reverse(TimerFire {
                deadline,
                op,
                sequence,
            }));
            self.inner.timer_ready.notify_one();
        }
        Ok(op)
    }

    pub(crate) fn cancel(&self, generation_id: u64, op: PcOp) -> Status {
        if op == INVALID_OP {
            return INVALID_ARGUMENT;
        }
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = state.ops.get_mut(&op) else {
            return NOT_FOUND;
        };
        if entry.generation.id() != generation_id {
            return NOT_FOUND;
        }
        if entry.running {
            if entry.cancelled {
                return NOT_FOUND;
            }
            entry.cancelled = true;
            return OK;
        }
        let entry = state.ops.remove(&op).expect("entry existed above");
        if let Some(drop_user) = entry.drop_user {
            let queued = entry.generation.queue_cleanup();
            enqueue_drop(
                &self.inner,
                &mut state,
                DropItem {
                    queued,
                    drop_user,
                    user: entry.user,
                },
            );
        }
        compact_timers(&mut state);
        OK
    }

    /// Cancels all pending tasks and timers owned by `generation_id` and
    /// schedules their `drop_user` callbacks on reserved teardown capacity
    /// before drain waiting begins.
    ///
    /// Must be called after `generation.begin_drain()`.
    pub(crate) fn revoke_generation(&self, generation_id: u64) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let owned: Vec<PcOp> = state
            .ops
            .iter()
            .filter(|(_, entry)| entry.generation.id() == generation_id)
            .map(|(&op, _)| op)
            .collect();
        for op in owned {
            let running = state.ops.get(&op).is_some_and(|entry| entry.running);
            if running {
                if let Some(entry) = state.ops.get_mut(&op) {
                    entry.cancelled = true;
                }
            } else if let Some(entry) = state.ops.remove(&op)
                && let Some(drop_user) = entry.drop_user
            {
                // Register queued cleanup while holding the scheduler lock so
                // `wait_drained` cannot miss it, and dispatch on reserved
                // teardown capacity outside the normal work queue.
                let queued = entry.generation.queue_cleanup();
                enqueue_drop(
                    &self.inner,
                    &mut state,
                    DropItem {
                        queued,
                        drop_user,
                        user: entry.user,
                    },
                );
            }
        }
        compact_timers(&mut state);
        self.inner.timer_ready.notify_one();
    }
}

impl Drop for TaskScheduler {
    fn drop(&mut self) {
        {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.shutdown = true;
        }
        self.inner.work_ready.notify_all();
        self.inner.drop_ready.notify_all();
        self.inner.timer_ready.notify_all();
        let threads = std::mem::take(
            &mut *self.threads.lock().unwrap_or_else(PoisonError::into_inner),
        );
        for handle in threads {
            let _ = handle.join();
        }
    }
}

/// Validates a raw `TimerSpecV1` pointer by reading only its `struct_size`
/// prefix before reading the remaining fields.
unsafe fn read_timer_spec(spec: *const TimerSpecV1) -> Result<TimerSpecV1, Status> {
    if spec.is_null() || !spec.is_aligned() {
        return Err(INVALID_ARGUMENT);
    }
    // SAFETY: caller guarantees at least the 4-byte `struct_size` prefix is readable.
    let struct_size = unsafe { (&raw const (*spec).struct_size).read() };
    if struct_size < size_of::<TimerSpecV1>() as u32 {
        return Err(INVALID_ARGUMENT);
    }
    // SAFETY: `struct_size` covers the full `TimerSpecV1` POD layout.
    Ok(unsafe { spec.read() })
}

fn maybe_spawn_overflow_teardown(inner: &Arc<SchedulerInner>, state: &mut SchedulerState) {
    // If pending teardown work remains and every teardown worker is occupied
    // (for example, another plugin's destructors filled the base workers),
    // spin up an overflow teardown thread up to the cap so a healthy plugin's
    // already-queued cleanup is never stranded.
    if !state.drop_queue.is_empty()
        && state.busy_teardown_workers >= state.teardown_workers
        && state.teardown_workers < MAX_TEARDOWN_WORKERS
    {
        let overflow_inner = Arc::clone(inner);
        if thread::Builder::new()
            .name("protoncord-teardown-overflow".into())
            .spawn(move || teardown_loop(overflow_inner, true))
            .is_ok()
        {
            state.teardown_workers += 1;
        }
    }
}

fn enqueue_drop(inner: &Arc<SchedulerInner>, state: &mut SchedulerState, item: DropItem) {
    state.drop_queue.push_back(item);
    maybe_spawn_overflow_teardown(inner, state);
    inner.drop_ready.notify_one();
}

fn validate_lane(lane: u32) -> Result<(), Status> {
    match lane {
        LANE_WORKER => Ok(()),
        LANE_UI | LANE_EVENTS => Err(UNSUPPORTED),
        _ => Err(INVALID_ARGUMENT),
    }
}

fn allocate_op(state: &mut SchedulerState) -> PcOp {
    let op = state.next_op;
    state.next_op = state.next_op.wrapping_add(1).max(1);
    op
}

fn compact_timers(state: &mut SchedulerState) {
    if state.timers.len() > state.ops.len().saturating_mul(2).saturating_add(64) {
        state.timers.retain(|Reverse(fire)| {
            state
                .ops
                .get(&fire.op)
                .is_some_and(|entry| entry.timer_sequence == fire.sequence && !entry.cancelled)
        });
    }
}

fn timer_loop(inner: Arc<SchedulerInner>) {
    let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if state.shutdown {
            break;
        }
        let Some(Reverse(next)) = state.timers.peek() else {
            state = inner
                .timer_ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let live = state.ops.get(&next.op).is_some_and(|entry| {
            entry.timer_sequence == next.sequence && !entry.cancelled && !entry.running
        });
        if !live {
            state.timers.pop();
            continue;
        }
        let now = Instant::now();
        if next.deadline <= now {
            let Reverse(fired) = state.timers.pop().expect("peeked entry");
            if let Some(entry) = state.ops.get_mut(&fired.op) {
                entry.timer_sequence = entry.timer_sequence.wrapping_add(1);
            }
            queue_work(&inner, &mut state, fired.op);
            continue;
        }
        let wait = next.deadline - now;
        let (guard, _) = inner
            .timer_ready
            .wait_timeout(state, wait)
            .unwrap_or_else(PoisonError::into_inner);
        state = guard;
    }
}

fn teardown_loop(inner: Arc<SchedulerInner>, overflow: bool) {
    let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        while state.drop_queue.is_empty() && !state.shutdown {
            if overflow {
                let (guard, result) = inner
                    .drop_ready
                    .wait_timeout(state, OVERFLOW_IDLE_TIMEOUT)
                    .unwrap_or_else(PoisonError::into_inner);
                state = guard;
                if result.timed_out() && state.drop_queue.is_empty() {
                    state.teardown_workers = state.teardown_workers.saturating_sub(1);
                    return;
                }
            } else {
                state = inner
                    .drop_ready
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        let Some(item) = state.drop_queue.pop_front() else {
            if state.shutdown {
                if overflow {
                    state.teardown_workers = state.teardown_workers.saturating_sub(1);
                }
                break;
            }
            continue;
        };
        state.busy_teardown_workers += 1;
        // If taking this item consumed the last idle teardown worker while
        // more items remain queued (e.g. a batch queued while all base workers
        // were idle), spin up overflow capacity now so remaining items cannot
        // be stranded behind stalled destructors.
        maybe_spawn_overflow_teardown(&inner, &mut state);
        drop(state);

        // Promote from queued cleanup to started in-flight right before
        // entering plugin code so drain timeouts can distinguish queued vs
        // started-and-stalled destructors.
        let running = item.queued.start();
        let _ = catch_plugin_void(|| {
            // SAFETY: host owns `user` and invokes `drop_user` once.
            unsafe { (item.drop_user)(item.user as *mut c_void) };
        });
        drop(running);

        state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.busy_teardown_workers = state.busy_teardown_workers.saturating_sub(1);
    }
}

/// Queues `op` for a worker, and starts another worker when every one
/// there is is busy.
fn queue_work(inner: &Arc<SchedulerInner>, state: &mut SchedulerState, op: PcOp) {
    state.work_queue.push_back(op);
    if state.workers > 0 && state.busy_workers + state.work_queue.len() > state.workers && state.workers < MAX_WORKERS {
        let extra = Arc::clone(inner);
        let started = thread::Builder::new()
            .name("protoncord-worker-extra".into())
            .stack_size(256 * 1024)
            .spawn(move || worker_loop(extra, true));
        if started.is_ok() {
            state.workers += 1;
        }
    }
    inner.work_ready.notify_one();
}

/// Runs queued tasks. An `extra` worker ends once it has had nothing to do
/// for a while.
fn worker_loop(inner: Arc<SchedulerInner>, extra: bool) {
    let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        while state.work_queue.is_empty() && !state.shutdown {
            if !extra {
                state = inner.work_ready.wait(state).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let (next, waited) =
                inner.work_ready.wait_timeout(state, OVERFLOW_IDLE_TIMEOUT).unwrap_or_else(PoisonError::into_inner);
            state = next;
            if waited.timed_out() && state.work_queue.is_empty() && !state.shutdown {
                state.workers -= 1;
                return;
            }
        }
        let Some(op) = state.work_queue.pop_front() else {
            if state.shutdown {
                break;
            }
            continue;
        };
        let Some(entry) = state.ops.get_mut(&op) else {
            continue;
        };
        if entry.cancelled || entry.running {
            continue;
        }
        let Some(guard) = entry.generation.try_enter() else {
            // The generation began draining before `revoke_generation`
            // acquired this lock. Route `drop_user` to reserved teardown
            // capacity while still holding `state` so `wait_drained` tracks
            // it and normal worker threads never block on revoked destructors.
            let entry = state.ops.remove(&op).expect("entry existed above");
            if let Some(drop_user) = entry.drop_user {
                let queued = entry.generation.queue_cleanup();
                enqueue_drop(
                    &inner,
                    &mut state,
                    DropItem {
                        queued,
                        drop_user,
                        user: entry.user,
                    },
                );
            }
            continue;
        };
        entry.running = true;
        let callback = entry.callback;
        let user = entry.user;
        state.busy_workers += 1;
        drop(state);

        let status = catch_plugin_status(|| {
            // SAFETY: generation is held in-flight and op is serialized.
            unsafe { callback(user as *mut c_void, op) }
        });

        state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.busy_workers -= 1;
        let mut panicked_info: Option<(String, Option<Arc<Logger>>)> = None;
        if let Some(entry) = state.ops.get_mut(&op) {
            let repeat = entry
                .interval
                .filter(|_| status == OK && !entry.cancelled && entry.generation.is_active());
            if let Some(interval) = repeat {
                entry.running = false;
                entry.timer_sequence = entry.timer_sequence.wrapping_add(1);
                let sequence = entry.timer_sequence;
                if let Some(deadline) = Instant::now().checked_add(interval) {
                    state.timers.push(Reverse(TimerFire {
                        deadline,
                        op,
                        sequence,
                    }));
                    inner.timer_ready.notify_one();
                } else if let Some(entry) = state.ops.remove(&op) {
                    if status == PLUGIN_PANICKED {
                        panicked_info = Some((entry.plugin_id, entry.logger));
                    }
                    if let Some(drop_user) = entry.drop_user {
                        // Queue finalizer BEFORE dropping `guard` so drain
                        // accounting never transiently hits zero, and run it
                        // on teardown capacity so a stalled `drop_user` can
                        // never occupy a normal worker thread.
                        let queued = entry.generation.queue_cleanup();
                        enqueue_drop(
                            &inner,
                            &mut state,
                            DropItem {
                                queued,
                                drop_user,
                                user: entry.user,
                            },
                        );
                    }
                }
            } else if let Some(entry) = state.ops.remove(&op) {
                if status == PLUGIN_PANICKED {
                    panicked_info = Some((entry.plugin_id, entry.logger));
                }
                if let Some(drop_user) = entry.drop_user {
                    let queued = entry.generation.queue_cleanup();
                    enqueue_drop(
                        &inner,
                        &mut state,
                        DropItem {
                            queued,
                            drop_user,
                            user: entry.user,
                        },
                    );
                }
            }
        }
        drop(state);

        if let Some((plugin_id, Some(logger))) = panicked_info {
            logger.line(&plugin_id, "ERROR", "task or timer callback panicked");
        }
        drop(guard);
        state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::generation::{DrainTimeout, Phase};
    use protoncord_phoenix_api::CANCELLED;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct Probe {
        runs: AtomicUsize,
        drops: AtomicUsize,
    }

    impl Probe {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                runs: AtomicUsize::new(0),
                drops: AtomicUsize::new(0),
            })
        }
    }

    unsafe extern "C" fn count_run(user: *mut c_void, _op: PcOp) -> Status {
        // SAFETY: user is a boxed Arc<Probe>.
        let probe = unsafe { &*user.cast::<Arc<Probe>>() };
        probe.runs.fetch_add(1, Ordering::SeqCst);
        OK
    }

    unsafe extern "C" fn count_drop(user: *mut c_void) {
        // SAFETY: user is a boxed Arc<Probe>, dropped once.
        let probe = unsafe { Box::from_raw(user.cast::<Arc<Probe>>()) };
        probe.drops.fetch_add(1, Ordering::SeqCst);
    }

    fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        predicate()
    }

    #[test]
    fn spawn_runs_on_worker_and_drops_user_once() {
        let scheduler = TaskScheduler::new(2);
        let generation = Generation::new();
        let probe = Probe::new();
        let user = Box::into_raw(Box::new(Arc::clone(&probe))).cast::<c_void>();

        let op = scheduler
            .spawn(
                &generation,
                "test.plugin",
                None,
                LANE_WORKER,
                count_run,
                Some(count_drop),
                user,
            )
            .unwrap();
        assert_ne!(op, INVALID_OP);
        assert!(wait_until(Duration::from_secs(2), || {
            probe.runs.load(Ordering::SeqCst) == 1 && probe.drops.load(Ordering::SeqCst) == 1
        }));
    }

    /// Waits until as many tasks as were spawned all run at once.
    unsafe extern "C" fn wait_for_all(user: *mut c_void, _op: PcOp) -> Status {
        // SAFETY: user is a boxed Arc<(AtomicUsize, usize)>, kept by the test.
        let (running, all) = unsafe { &**user.cast::<Arc<(AtomicUsize, usize)>>() };
        running.fetch_add(1, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(30);
        while running.load(Ordering::SeqCst) < *all && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        OK
    }

    #[test]
    fn tasks_that_block_do_not_hold_up_the_others() {
        const TASKS: usize = 6;
        let scheduler = TaskScheduler::new(2);
        let generation = Generation::new();
        let shared = Box::into_raw(Box::new(Arc::new((AtomicUsize::new(0), TASKS))));
        let started = Instant::now();
        for _ in 0..TASKS {
            scheduler.spawn(&generation, "test.plugin", None, LANE_WORKER, wait_for_all, None, shared.cast()).unwrap();
        }
        // SAFETY: the box lives until here, after every task has run.
        let running = unsafe { &*shared };
        assert!(wait_until(Duration::from_secs(25), || running.0.load(Ordering::SeqCst) == TASKS));
        assert!(started.elapsed() < Duration::from_secs(25), "six tasks ran at once on a pool of two");
        let state = || scheduler.inner.state.lock().unwrap_or_else(PoisonError::into_inner).workers;
        assert!(state() >= TASKS);
        // The extra workers go once there is nothing for them to do (with time
        // to spare when every other test runs too).
        assert!(wait_until(OVERFLOW_IDLE_TIMEOUT + Duration::from_secs(20), || state() == 2));
        drop(unsafe { Box::from_raw(shared) });
    }

    #[test]
    fn cancel_pending_timer_prevents_callback_and_runs_drop_user() {
        let scheduler = TaskScheduler::new(2);
        let generation = Generation::new();
        let probe = Probe::new();
        let user = Box::into_raw(Box::new(Arc::clone(&probe))).cast::<c_void>();
        let spec = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms: 60_000,
            interval_ms: 0,
        };

        let op = scheduler
            .timer(
                &generation,
                "test.plugin",
                None,
                &spec,
                count_run,
                Some(count_drop),
                user,
            )
            .unwrap();
        assert_eq!(scheduler.cancel(generation.id(), op), OK);
        assert_eq!(scheduler.cancel(generation.id(), op), NOT_FOUND);
        assert!(wait_until(Duration::from_secs(2), || {
            probe.drops.load(Ordering::SeqCst) == 1
        }));
        assert_eq!(probe.runs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn repeating_timer_ticks_and_stops_on_cancel_or_cancelled_return() {
        let scheduler = TaskScheduler::new(2);
        let generation = Generation::new();
        let probe = Probe::new();
        let user = Box::into_raw(Box::new(Arc::clone(&probe))).cast::<c_void>();
        let spec = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms: 10,
            interval_ms: 10,
        };

        let op = scheduler
            .timer(
                &generation,
                "test.plugin",
                None,
                &spec,
                count_run,
                Some(count_drop),
                user,
            )
            .unwrap();
        assert!(wait_until(Duration::from_secs(2), || {
            probe.runs.load(Ordering::SeqCst) >= 3
        }));
        assert_eq!(scheduler.cancel(generation.id(), op), OK);
        assert!(wait_until(Duration::from_secs(2), || {
            probe.drops.load(Ordering::SeqCst) == 1
        }));
        let after_cancel = probe.runs.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(60));
        assert_eq!(probe.runs.load(Ordering::SeqCst), after_cancel);

        unsafe extern "C" fn stop_on_second(user: *mut c_void, _op: PcOp) -> Status {
            // SAFETY: user is a boxed Arc<Probe>.
            let probe = unsafe { &*user.cast::<Arc<Probe>>() };
            if probe.runs.fetch_add(1, Ordering::SeqCst) >= 1 {
                CANCELLED
            } else {
                OK
            }
        }
        let self_stop = Probe::new();
        let user = Box::into_raw(Box::new(Arc::clone(&self_stop))).cast::<c_void>();
        scheduler
            .timer(
                &generation,
                "test.plugin",
                None,
                &spec,
                stop_on_second,
                Some(count_drop),
                user,
            )
            .unwrap();
        assert!(wait_until(Duration::from_secs(2), || {
            self_stop.drops.load(Ordering::SeqCst) == 1
        }));
        assert_eq!(self_stop.runs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn no_callback_runs_after_unload_drain() {
        let scheduler = TaskScheduler::new(2);
        let generation = Generation::new();
        let probe = Probe::new();

        let repeating = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms: 5,
            interval_ms: 5,
        };
        let delayed = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms: 40,
            interval_ms: 0,
        };

        for spec in [repeating, delayed] {
            let user = Box::into_raw(Box::new(Arc::clone(&probe))).cast::<c_void>();
            scheduler
                .timer(
                    &generation,
                    "test.plugin",
                    None,
                    &spec,
                    count_run,
                    Some(count_drop),
                    user,
                )
                .unwrap();
        }
        assert!(wait_until(Duration::from_secs(2), || {
            probe.runs.load(Ordering::SeqCst) >= 2
        }));

        // Unload sequence: tombstone -> revoke -> drain.
        generation.begin_drain();
        scheduler.revoke_generation(generation.id());
        assert_eq!(generation.wait_drained(Duration::from_secs(2)), Ok(()));

        // All destructors must have finished before drain returned.
        assert_eq!(probe.drops.load(Ordering::SeqCst), 2);
        let count_at_unload = probe.runs.load(Ordering::SeqCst);

        // New registrations from the drained generation are rejected.
        assert_eq!(
            scheduler.spawn(
                &generation,
                "test.plugin",
                None,
                LANE_WORKER,
                count_run,
                None,
                std::ptr::null_mut(),
            ),
            Err(INVALID_STATE)
        );

        thread::sleep(Duration::from_millis(100));
        assert_eq!(probe.runs.load(Ordering::SeqCst), count_at_unload);
    }

    #[test]
    fn teardown_is_not_blocked_by_busy_normal_workers() {
        struct Gate {
            entered: AtomicUsize,
            release: Mutex<bool>,
            cv: Condvar,
        }

        unsafe extern "C" fn occupy_worker(user: *mut c_void, _op: PcOp) -> Status {
            // SAFETY: user is a boxed Arc<Gate>.
            let gate = unsafe { &*user.cast::<Arc<Gate>>() };
            gate.entered.fetch_add(1, Ordering::SeqCst);
            let mut released = gate.release.lock().unwrap();
            while !*released {
                released = gate.cv.wait(released).unwrap();
            }
            OK
        }

        unsafe extern "C" fn drop_gate(user: *mut c_void) {
            // SAFETY: user is a boxed Arc<Gate>.
            unsafe { drop(Box::from_raw(user.cast::<Arc<Gate>>())) };
        }

        let scheduler = TaskScheduler::new(2);
        let busy_gen = Generation::new();
        let healthy_gen = Generation::new();
        let gate = Arc::new(Gate {
            entered: AtomicUsize::new(0),
            release: Mutex::new(false),
            cv: Condvar::new(),
        });

        // Saturate EVERY normal worker thread with blocked work from another plugin.
        for _ in 0..2 {
            let user = Box::into_raw(Box::new(Arc::clone(&gate))).cast::<c_void>();
            scheduler
                .spawn(
                    &busy_gen,
                    "busy.plugin",
                    None,
                    LANE_WORKER,
                    occupy_worker,
                    Some(drop_gate),
                    user,
                )
                .unwrap();
        }
        assert!(wait_until(Duration::from_secs(2), || {
            gate.entered.load(Ordering::SeqCst) == 2
        }));

        // Register pending tasks and timers with destructors on a healthy plugin.
        let healthy_probe = Probe::new();
        let spec = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms: 60_000,
            interval_ms: 0,
        };
        for _ in 0..3 {
            let user = Box::into_raw(Box::new(Arc::clone(&healthy_probe))).cast::<c_void>();
            scheduler
                .timer(
                    &healthy_gen,
                    "healthy.plugin",
                    None,
                    &spec,
                    count_run,
                    Some(count_drop),
                    user,
                )
                .unwrap();
        }
        let queued_user = Box::into_raw(Box::new(Arc::clone(&healthy_probe))).cast::<c_void>();
        scheduler
            .spawn(
                &healthy_gen,
                "healthy.plugin",
                None,
                LANE_WORKER,
                count_run,
                Some(count_drop),
                queued_user,
            )
            .unwrap();

        // Revoke and drain the healthy plugin while ALL normal workers remain blocked.
        healthy_gen.begin_drain();
        scheduler.revoke_generation(healthy_gen.id());
        assert_eq!(healthy_gen.wait_drained(Duration::from_millis(500)), Ok(()));
        assert_eq!(healthy_gen.phase(), Phase::Draining);
        assert_eq!(healthy_probe.drops.load(Ordering::SeqCst), 4);
        assert_eq!(healthy_probe.runs.load(Ordering::SeqCst), 0);

        // Release blocked workers so the test scheduler shuts down cleanly.
        *gate.release.lock().unwrap() = true;
        gate.cv.notify_all();
        busy_gen.begin_drain();
        scheduler.revoke_generation(busy_gen.id());
        assert_eq!(busy_gen.wait_drained(Duration::from_secs(2)), Ok(()));
    }

    #[test]
    fn hung_callback_times_out_drain_and_marks_faulted() {
        struct Gate {
            entered: AtomicBool,
            release: Mutex<bool>,
            cv: Condvar,
            dropped: AtomicBool,
        }

        unsafe extern "C" fn block_until_released(user: *mut c_void, _op: PcOp) -> Status {
            // SAFETY: user is a boxed Arc<Gate>.
            let gate = unsafe { &*user.cast::<Arc<Gate>>() };
            gate.entered.store(true, Ordering::Release);
            let mut released = gate.release.lock().unwrap();
            while !*released {
                released = gate.cv.wait(released).unwrap();
            }
            OK
        }

        unsafe extern "C" fn drop_gate(user: *mut c_void) {
            // SAFETY: user is a boxed Arc<Gate>.
            let gate = unsafe { Box::from_raw(user.cast::<Arc<Gate>>()) };
            gate.dropped.store(true, Ordering::Release);
        }

        let scheduler = TaskScheduler::new(2);
        let generation = Generation::new();
        let gate = Arc::new(Gate {
            entered: AtomicBool::new(false),
            release: Mutex::new(false),
            cv: Condvar::new(),
            dropped: AtomicBool::new(false),
        });
        let user = Box::into_raw(Box::new(Arc::clone(&gate))).cast::<c_void>();
        scheduler
            .spawn(
                &generation,
                "hung.plugin",
                None,
                LANE_WORKER,
                block_until_released,
                Some(drop_gate),
                user,
            )
            .unwrap();
        assert!(wait_until(Duration::from_secs(2), || {
            gate.entered.load(Ordering::Acquire)
        }));

        generation.begin_drain();
        scheduler.revoke_generation(generation.id());
        assert_eq!(
            generation.wait_drained(Duration::from_millis(60)),
            Err(DrainTimeout {
                in_flight: 1,
                queued_cleanup: 0,
            })
        );
        assert_eq!(generation.phase(), Phase::Faulted);
        assert!(!gate.dropped.load(Ordering::Acquire));

        // Release the blocked worker so the test's scheduler shuts down cleanly.
        *gate.release.lock().unwrap() = true;
        gate.cv.notify_all();
        assert!(wait_until(Duration::from_secs(2), || {
            gate.dropped.load(Ordering::Acquire)
        }));
    }

    #[test]
    fn hung_drop_user_reports_started_in_flight_and_does_not_block_other_plugin_teardown() {
        struct DropGate {
            entered: AtomicBool,
            release: Mutex<bool>,
            cv: Condvar,
        }

        unsafe extern "C" fn block_in_drop(user: *mut c_void) {
            // SAFETY: user is a boxed Arc<DropGate>.
            let gate = unsafe { Box::from_raw(user.cast::<Arc<DropGate>>()) };
            gate.entered.store(true, Ordering::Release);
            let mut released = gate.release.lock().unwrap();
            while !*released {
                released = gate.cv.wait(released).unwrap();
            }
        }

        let scheduler = TaskScheduler::new(2);
        let stuck_gen = Generation::new();
        let healthy_gen = Generation::new();
        let gate = Arc::new(DropGate {
            entered: AtomicBool::new(false),
            release: Mutex::new(false),
            cv: Condvar::new(),
        });
        let spec = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms: 60_000,
            interval_ms: 0,
        };
        // Stall all base teardown workers with stuck `drop_user` callbacks.
        for _ in 0..TEARDOWN_WORKERS {
            let user = Box::into_raw(Box::new(Arc::clone(&gate))).cast::<c_void>();
            scheduler
                .timer(
                    &stuck_gen,
                    "stuck.drop",
                    None,
                    &spec,
                    count_run,
                    Some(block_in_drop),
                    user,
                )
                .unwrap();
        }
        stuck_gen.begin_drain();
        scheduler.revoke_generation(stuck_gen.id());
        assert!(wait_until(Duration::from_secs(2), || {
            gate.entered.load(Ordering::Acquire)
        }));
        let err = stuck_gen
            .wait_drained(Duration::from_millis(80))
            .unwrap_err();
        assert!(err.in_flight >= 1);
        assert_eq!(stuck_gen.phase(), Phase::Faulted);

        // A healthy plugin still drains cleanly via overflow teardown capacity.
        let probe = Probe::new();
        let user = Box::into_raw(Box::new(Arc::clone(&probe))).cast::<c_void>();
        scheduler
            .timer(
                &healthy_gen,
                "healthy.drop",
                None,
                &spec,
                count_run,
                Some(count_drop),
                user,
            )
            .unwrap();
        healthy_gen.begin_drain();
        scheduler.revoke_generation(healthy_gen.id());
        assert_eq!(healthy_gen.wait_drained(Duration::from_secs(2)), Ok(()));
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);

        // Release stuck drop_user threads for clean scheduler teardown.
        *gate.release.lock().unwrap() = true;
        gate.cv.notify_all();
    }

    #[test]
    fn truncated_timer_spec_prefix_is_rejected_without_oob_read() {
        #[repr(C, align(8))]
        struct PrefixOnly {
            struct_size: u32,
            version: u32,
        }
        let short = PrefixOnly {
            struct_size: size_of::<PrefixOnly>() as u32,
            version: TIMER_SPEC_VERSION,
        };
        let scheduler = TaskScheduler::new(1);
        let generation = Generation::new();
        assert_eq!(
            unsafe {
                scheduler.timer_raw(
                    &generation,
                    "short.spec",
                    None,
                    (&raw const short).cast::<TimerSpecV1>(),
                    count_run,
                    None,
                    std::ptr::null_mut(),
                )
            },
            Err(INVALID_ARGUMENT)
        );
    }

    #[test]
    fn panicking_repeating_timer_stops_and_drains_cleanly() {
        unsafe extern "C" fn panic_cb(user: *mut c_void, _op: PcOp) -> Status {
            // SAFETY: user is a boxed Arc<Probe>.
            let probe = unsafe { &*user.cast::<Arc<Probe>>() };
            probe.runs.fetch_add(1, Ordering::SeqCst);
            PLUGIN_PANICKED
        }

        let scheduler = TaskScheduler::new(2);
        let generation = Generation::new();
        let probe = Probe::new();
        let user = Box::into_raw(Box::new(Arc::clone(&probe))).cast::<c_void>();
        let spec = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms: 5,
            interval_ms: 5,
        };
        scheduler
            .timer(
                &generation,
                "panic.plugin",
                None,
                &spec,
                panic_cb,
                Some(count_drop),
                user,
            )
            .unwrap();
        assert!(wait_until(Duration::from_secs(2), || {
            probe.drops.load(Ordering::SeqCst) == 1
        }));
        assert_eq!(probe.runs.load(Ordering::SeqCst), 1);

        generation.begin_drain();
        scheduler.revoke_generation(generation.id());
        assert_eq!(generation.wait_drained(Duration::from_secs(1)), Ok(()));
    }

    #[test]
    fn batch_of_stalled_and_healthy_teardown_jobs_spawns_overflow_on_dequeue() {
        struct DropGate {
            entered: AtomicUsize,
            release: Mutex<bool>,
            cv: Condvar,
        }

        unsafe extern "C" fn block_in_drop(user: *mut c_void) {
            // SAFETY: user is a boxed Arc<DropGate>.
            let gate = unsafe { Box::from_raw(user.cast::<Arc<DropGate>>()) };
            gate.entered.fetch_add(1, Ordering::SeqCst);
            let mut released = gate.release.lock().unwrap();
            while !*released {
                released = gate.cv.wait(released).unwrap();
            }
        }

        let scheduler = TaskScheduler::new(1);
        let stuck_gen = Generation::new();
        let healthy_gen = Generation::new();
        let gate = Arc::new(DropGate {
            entered: AtomicUsize::new(0),
            release: Mutex::new(false),
            cv: Condvar::new(),
        });
        let healthy_probe = Probe::new();

        scheduler.ensure_started().unwrap();

        // Queue TEARDOWN_WORKERS stalled destructors AND a healthy destructor
        // in one atomic batch while all base teardown workers are still idle
        // (`busy_teardown_workers == 0`), so enqueue_drop does not spawn
        // overflow; the worker taking the last idle slot must spawn overflow.
        {
            let mut state = scheduler
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            assert_eq!(state.busy_teardown_workers, 0);
            for _ in 0..TEARDOWN_WORKERS {
                let queued = stuck_gen.queue_cleanup();
                let user = Box::into_raw(Box::new(Arc::clone(&gate))) as usize;
                enqueue_drop(
                    &scheduler.inner,
                    &mut state,
                    DropItem {
                        queued,
                        drop_user: block_in_drop,
                        user,
                    },
                );
            }
            let queued = healthy_gen.queue_cleanup();
            let user = Box::into_raw(Box::new(Arc::clone(&healthy_probe))) as usize;
            enqueue_drop(
                &scheduler.inner,
                &mut state,
                DropItem {
                    queued,
                    drop_user: count_drop,
                    user,
                },
            );
            assert_eq!(state.teardown_workers, TEARDOWN_WORKERS);
        }

        stuck_gen.begin_drain();
        healthy_gen.begin_drain();

        // Healthy generation must drain promptly even though no further
        // enqueues occur after both base teardown workers stall.
        assert_eq!(healthy_gen.wait_drained(Duration::from_secs(2)), Ok(()));
        assert_eq!(healthy_probe.drops.load(Ordering::SeqCst), 1);

        // Release stalled destructors so scheduler shuts down cleanly.
        assert!(wait_until(Duration::from_secs(2), || {
            gate.entered.load(Ordering::SeqCst) == TEARDOWN_WORKERS
        }));
        *gate.release.lock().unwrap() = true;
        gate.cv.notify_all();
        assert_eq!(stuck_gen.wait_drained(Duration::from_secs(2)), Ok(()));
    }

    #[test]
    fn post_callback_drop_user_runs_on_teardown_pool_without_blocking_normal_workers() {
        struct DropGate {
            entered: AtomicUsize,
            release: Mutex<bool>,
            cv: Condvar,
        }

        unsafe extern "C" fn fast_cb(_user: *mut c_void, _op: PcOp) -> Status {
            OK
        }

        unsafe extern "C" fn block_in_drop(user: *mut c_void) {
            // SAFETY: user is a boxed Arc<DropGate>.
            let gate = unsafe { Box::from_raw(user.cast::<Arc<DropGate>>()) };
            gate.entered.fetch_add(1, Ordering::SeqCst);
            let mut released = gate.release.lock().unwrap();
            while !*released {
                released = gate.cv.wait(released).unwrap();
            }
        }

        // Only 2 normal workers; run 2 tasks whose callbacks return immediately
        // and whose post-callback `drop_user` stalls.
        let scheduler = TaskScheduler::new(2);
        let stalling_gen = Generation::new();
        let healthy_gen = Generation::new();
        let gate = Arc::new(DropGate {
            entered: AtomicUsize::new(0),
            release: Mutex::new(false),
            cv: Condvar::new(),
        });

        for _ in 0..2 {
            let user = Box::into_raw(Box::new(Arc::clone(&gate))).cast::<c_void>();
            scheduler
                .spawn(
                    &stalling_gen,
                    "stalling.drop",
                    None,
                    LANE_WORKER,
                    fast_cb,
                    Some(block_in_drop),
                    user,
                )
                .unwrap();
        }
        assert!(wait_until(Duration::from_secs(2), || {
            gate.entered.load(Ordering::SeqCst) == 2
        }));

        // Both normal workers must remain completely free to run a healthy plugin's task.
        let healthy_probe = Probe::new();
        let user = Box::into_raw(Box::new(Arc::clone(&healthy_probe))).cast::<c_void>();
        scheduler
            .spawn(
                &healthy_gen,
                "healthy.plugin",
                None,
                LANE_WORKER,
                count_run,
                Some(count_drop),
                user,
            )
            .unwrap();
        assert!(wait_until(Duration::from_secs(2), || {
            healthy_probe.runs.load(Ordering::SeqCst) == 1
                && healthy_probe.drops.load(Ordering::SeqCst) == 1
        }));

        // Release stalled destructors for clean teardown.
        *gate.release.lock().unwrap() = true;
        gate.cv.notify_all();
        stalling_gen.begin_drain();
        scheduler.revoke_generation(stalling_gen.id());
        assert_eq!(stalling_gen.wait_drained(Duration::from_secs(2)), Ok(()));
    }
}
