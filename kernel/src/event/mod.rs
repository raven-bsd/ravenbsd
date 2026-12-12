// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel event-queue objects and timer/user-event readiness state.

#[path = "../../../crates/raven-evq-core/src/lib.rs"]
pub(crate) mod evq_core;

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};

use crate::process::handle::{Object, Table};
use crate::process::{Process, ProcessState};
use crate::sched::wait::WaitQueue;
use crate::sync::IrqSpinLock;
use crate::time;

pub use self::evq_core::SIGNALED;
pub use self::evq_core::{HUP, READABLE};

/// An event queue registration table with waiters.
#[allow(dead_code)] // Wake integration is completed by the source hooks in this module.
pub struct EventQueue {
    /// Process whose handle values form registration keys.
    pub owner: u64,
    /// The pure edge/level state machine.
    pub state: IrqSpinLock<evq_core::Queue>,
    /// Threads blocked in `EVQ_WAIT`.
    pub waiters: WaitQueue,
    /// Only one thread may block in one wait call.
    pub waiting: AtomicBool,
    /// Set by the process-exit hook; the queue no longer represents a live event source.
    retired: AtomicBool,
}

impl EventQueue {
    /// Construct an empty event queue.
    pub const fn new(owner: u64) -> Self {
        Self {
            owner,
            state: IrqSpinLock::new(evq_core::Queue::new()),
            waiters: WaitQueue::new(),
            waiting: AtomicBool::new(false),
            retired: AtomicBool::new(false),
        }
    }
}

/// A monotonic timer object.
pub struct Timer {
    deadline: AtomicU64,
    interval: AtomicU64,
    quota: Arc<core::sync::atomic::AtomicU32>,
}

/// Live timer objects (S69 cleanup evidence).
static LIVE_TIMERS: AtomicU64 = AtomicU64::new(0);

/// Number of live timer objects across all processes.
pub fn live_timers() -> u64 {
    LIVE_TIMERS.load(Ordering::Acquire)
}

impl Timer {
    /// Construct a disarmed timer.
    pub fn new(quota: Arc<core::sync::atomic::AtomicU32>) -> Self {
        LIVE_TIMERS.fetch_add(1, Ordering::AcqRel);
        Self {
            deadline: AtomicU64::new(0),
            interval: AtomicU64::new(0),
            quota,
        }
    }

    /// Arm or disarm the timer. Periodic deadlines advance from their prior deadline.
    pub fn set(&self, now: u64, initial: u64, interval: u64) {
        if initial == 0 {
            self.interval.store(0, Ordering::Release);
            self.deadline.store(0, Ordering::Release);
            return;
        }
        self.interval.store(interval, Ordering::Release);
        self.deadline
            .store(now.saturating_add(initial), Ordering::Release);
    }

    /// The armed absolute deadline, or `0` when the timer is disarmed.
    pub fn deadline(&self) -> u64 {
        self.deadline.load(Ordering::Acquire)
    }

    /// Ready state at `now`, without consuming a period.
    ///
    /// This is the predicate form used by readiness scans and enqueue checks; it must stay
    /// side-effect free so probing twice cannot lose a timer event.
    pub fn peek(&self, now: u64) -> bool {
        let deadline = self.deadline.load(Ordering::Acquire);
        deadline != 0 && now >= deadline
    }

    /// Consume the current period, advancing a periodic timer without drift.
    ///
    /// Returns false when the timer is not ready.  The compare-exchange makes a second consumer
    /// of the same period (another event queue watching the same timer) a no-op instead of
    /// skipping a whole period.
    pub fn consume(&self, now: u64) -> bool {
        loop {
            let deadline = self.deadline.load(Ordering::Acquire);
            if deadline == 0 || now < deadline {
                return false;
            }
            let interval = self.interval.load(Ordering::Acquire);
            let next = if interval == 0 {
                0
            } else {
                let elapsed = now.saturating_sub(deadline);
                let periods = elapsed.checked_div(interval).unwrap_or(0).saturating_add(1);
                deadline.saturating_add(periods.saturating_mul(interval))
            };
            if self
                .deadline
                .compare_exchange(deadline, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.quota.fetch_sub(1, Ordering::AcqRel);
        LIVE_TIMERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A pure user-space doorbell.
pub struct UserEvent {
    signalled: AtomicBool,
}

/// Maximum registered event queues.  The interrupt-context notification scan is bounded by this
/// constant; `EVQ_CREATE` fails with `ENOSPC` when it is exhausted.
pub const MAX_QUEUES: usize = 64;

/// Queues registered for broad source notifications.
///
/// The lock is interrupt-safe: the timer and device-interrupt source hooks take it, and a
/// process-context holder (registration or handle close) has interrupts disabled, so the handler
/// on that CPU cannot observe the lock held.
static QUEUES: IrqSpinLock<Vec<alloc::sync::Weak<EventQueue>>> = IrqSpinLock::new(Vec::new());

/// Record a queue so handle closure can synchronously delete its registrations.
pub fn register_queue(queue: &Arc<EventQueue>) -> Result<(), Errno> {
    let mut queues = QUEUES.lock();
    queues.retain(|weak| weak.strong_count() != 0);
    if queues.len() >= MAX_QUEUES {
        return Err(Errno::ENOSPC);
    }
    queues.push(Arc::downgrade(queue));
    Ok(())
}

/// Remove the dead queue's weak registration.
///
/// A blocked `EVQ_WAIT` keeps an `Arc<EventQueue>` on a kernel stack that thread exit abandons
/// without unwinding, so the object can outlive the process.  The registration table must still
/// drop the entry: otherwise `MAX_QUEUES` dead queues eventually reject a live `EVQ_CREATE`.
fn unregister_queue(queue: &Arc<EventQueue>) {
    QUEUES
        .lock()
        .retain(|weak| !weak.upgrade().is_some_and(|item| Arc::ptr_eq(&item, queue)));
}

/// Number of event queues whose owner still holds a strong reference (S69 evidence).
pub fn live_queues() -> u64 {
    QUEUES
        .lock()
        .iter()
        .filter_map(alloc::sync::Weak::upgrade)
        .filter(|queue| !queue.retired.load(Ordering::Acquire))
        .count() as u64
}

/// Level-true readiness for one registered source, evaluated at poll time.
///
/// This is the `seltrue`/`sel_setevents` donor arm: the value is computed from live state on
/// every call and is never cached. `EVQ_WAIT` calls it for each activated membership under one
/// process handle-table lock; the attach barrier calls it for the single membership it publishes.
/// Per kind: a pipe end reports its ring state, a duplex endpoint its pair state, a timer its
/// deadline predicate, a user event/IRQ/process its level transition, and a scheme server its
/// queued-request level. A live scheme file has no synchronous kernel poll op, so it reports 0
/// (see the arm below); the owning server answers the live level and the attached doorbell only
/// wakes the waiter. Called from process context, never from the timer interrupt.
pub(crate) fn readiness_locked(table: &Table, handle: Handle) -> u32 {
    // Poll observes a source, it does not read or write it. Every end is therefore pollable
    // with the handle alone: a pipe write end carries WRITE, a write-only pty/duplex carries
    // WRITE, and a READ-gated lookup would return EACCES before the readiness arm (K548).
    match table.get(handle, Rights::NONE) {
        Ok(Object::Pipe(end)) => end.readiness(),
        Ok(Object::Timer(timer)) if timer.peek(time::now_ns()) => SIGNALED,
        Ok(Object::UserEvent(event)) if event.ready() => SIGNALED,
        Ok(Object::Irq(irq)) if irq.pending() != 0 => SIGNALED,
        Ok(Object::Process(target)) if *target.state.lock() == ProcessState::Exited => SIGNALED,
        Ok(Object::Duplex(end)) => end.readiness(),
        Ok(Object::SchemeServer(server)) if !server.is_live() => HUP,
        Ok(Object::SchemeServer(server)) => server.owner.upgrade().map_or(HUP, |owner| {
            if owner.scheme_queue.lock().is_empty() {
                0
            } else {
                READABLE
            }
        }),
        Ok(Object::SchemeFile(file)) if *file.server.state.lock() == ProcessState::Exited => HUP,
        // K426: the kernel has no synchronous poll op for a scheme file, so it cannot report a
        // current level here. The live level belongs to the owning server (`Call::Poll` for a
        // socket, `GET_READY` for a pty); the attached doorbell is only the wake hint. Do not
        // invent READABLE|WRITABLE: a source with no answer stays blocked until a real
        // state-change wake, and the caller's live query then supplies the level.
        Ok(Object::SchemeFile(_)) => 0,
        _ => 0,
    }
}

/// Watch-table identity for one source object.
///
/// A handle value is local to its process, so the source is identified by a stable key shared by
/// every process that can reach it: the kernel object pointer for the process/timer/IRQ/user
/// event/scheme objects, and the shared pipe/duplex id for the two-ended objects. This is the
/// `struct selinfo` role of the NetBSD donor: the key names the source's watcher list.
pub struct SourceSpec {
    key: u64,
    timer: Option<Arc<Timer>>,
}

impl SourceSpec {
    fn key(key: u64) -> Self {
        Self { key, timer: None }
    }

    fn timer(timer: &Arc<Timer>) -> Self {
        Self {
            key: arc_key(timer),
            timer: Some(Arc::clone(timer)),
        }
    }
}

fn arc_key<T>(arc: &Arc<T>) -> u64 {
    Arc::as_ptr(arc) as usize as u64
}

/// Pipe and duplex ids are tagged above the user address space so they cannot alias an object
/// pointer (kernel pointers are in the high canonical half on x86-64 and below it on aarch64; the
/// tags are reserved and never produced by `Arc::as_ptr`).
const PIPE_KEY_TAG: u64 = 0x4000_0000_0000_0000;
const DUPLEX_KEY_TAG: u64 = 0x2000_0000_0000_0000;

/// Tagged watcher key for a pipe's shared ring id.
pub(crate) fn pipe_key(id: u64) -> u64 {
    PIPE_KEY_TAG | id
}

/// Tagged watcher key for a duplex pair id.
pub(crate) fn duplex_key(id: u64) -> u64 {
    DUPLEX_KEY_TAG | id
}

/// Resolve a handle to the source key used by the watcher table and by the transition call sites.
///
/// This is `selrecord`'s source lookup: the handle is the capability, so poll observes any live
/// source without a read/write data right (K548: a write-only pty/duplex must not be EACCES), and
/// the returned key is what `notify_source` matches.
pub fn source_spec(process: &Arc<Process>, handle: Handle) -> Result<SourceSpec, Errno> {
    let table = process.handles.lock();
    // Both pipe ends are observable even though only the read end carries READ.
    if let Ok(Object::Pipe(end)) = table.get(handle, Rights::NONE) {
        return Ok(SourceSpec::key(end.event_key()));
    }
    match table.get(handle, Rights::NONE) {
        Ok(Object::Timer(timer)) => Ok(SourceSpec::timer(timer)),
        Ok(Object::UserEvent(event)) => Ok(SourceSpec::key(arc_key(event))),
        Ok(Object::Irq(irq)) => Ok(SourceSpec::key(irq.event_key())),
        Ok(Object::Process(target)) => Ok(SourceSpec::key(arc_key(target))),
        Ok(Object::Duplex(end)) => Ok(SourceSpec::key(end.event_key())),
        // The scheme objects are the same `crate::ipc` types on every arch
        // (`arch::aarch64::ipc` re-exports `crate::ipc`); the previous x86-only gate left the
        // aarch64 netd EVQ_CTL ADD on its own `net:` server handle at EBADF.
        Ok(Object::SchemeServer(server)) => Ok(SourceSpec::key(
            server.owner.upgrade().as_ref().map_or_else(
                || Arc::as_ptr(server) as usize as u64,
                |owner| Arc::as_ptr(owner) as usize as u64,
            ),
        )),
        Ok(Object::SchemeFile(file)) => Ok(SourceSpec::key(arc_key(&file.server))),
        _ => Err(Errno::EBADF),
    }
}

/// One queue watching one source (`selinfo`'s named waiter).
///
/// The registration identity is `(queue identity, generation-bearing handle)`, not the handle
/// alone: the same source may be registered by two queues owned by one process, and OpenBSD keeps
/// one knote per `(kqueue, file)` (`kern_event.c::knote_activate`/`knote_locked` 2104-2142). The
/// table is sorted by source so a transition visits only that source's registrations.
struct Watch {
    source: u64,
    queue: Weak<EventQueue>,
    owner: u64,
    key: u32,
}

/// The same membership in handle order, so a close finds its queues without sweeping a source
/// index. Sorted by `(owner, key, source)`; `timer` says whether a [`TimerWatch`] also exists.
struct HandleWatch {
    owner: u64,
    key: u32,
    source: u64,
    queue: Weak<EventQueue>,
    timer: bool,
}

/// Both directions of the watcher index, published together under one lock.
struct WatchIndex {
    by_source: Vec<Watch>,
    by_handle: Vec<HandleWatch>,
}

impl WatchIndex {
    const fn new() -> Self {
        Self {
            by_source: Vec::new(),
            by_handle: Vec::new(),
        }
    }
}

/// One persistent timer registration.
///
/// The registration outlives an expiry: the due tick removes only the active deadline entry,
/// and the registration remains for the next period or `TIMER_SET`. `deadline` is the cached
/// deadline of the active entry this registration currently owns (`0` when none is queued).
struct TimerWatch {
    timer: Weak<Timer>,
    timer_key: u64,
    queue: Weak<EventQueue>,
    owner: u64,
    key: u32,
    deadline: u64,
}

/// One active deadline entry. Entries are inserted in deadline order and removed only when due
/// or when the owning registration is rearmed or detached; no pass sorts the whole table.
struct TimerDeadline {
    timer: Weak<Timer>,
    timer_key: u64,
    queue: Weak<EventQueue>,
    owner: u64,
    key: u32,
    deadline: u64,
}

/// The two timer indexes: stable registrations sorted by timer identity, and the active deadline
/// entries sorted by deadline. One lock publishes both, so the cached registration deadline and
/// its queued entry cannot diverge between a rearm and the tick.
struct TimerIndex {
    registrations: Vec<TimerWatch>,
    deadlines: Vec<TimerDeadline>,
}

impl TimerIndex {
    const fn new() -> Self {
        Self {
            registrations: Vec::new(),
            deadlines: Vec::new(),
        }
    }

    /// The registration range for one timer, found without scanning unrelated timers.
    fn timer_range(&self, timer_key: u64) -> (usize, usize) {
        (
            self.registrations
                .partition_point(|watch| watch.timer_key < timer_key),
            self.registrations
                .partition_point(|watch| watch.timer_key <= timer_key),
        )
    }

    /// Drop registrations and deadline entries whose object is gone.
    fn prune(&mut self) {
        self.registrations
            .retain(|watch| watch.queue.strong_count() != 0 && watch.timer.strong_count() != 0);
        self.deadlines
            .retain(|entry| entry.queue.strong_count() != 0 && entry.timer.strong_count() != 0);
    }
}

/// Registered source watchers in both lookup directions (`struct selinfo` list plus handle map).
static WATCHES: IrqSpinLock<WatchIndex> = IrqSpinLock::new(WatchIndex::new());
/// Persistent timer registrations and their active deadline entries.
static TIMER_INDEX: IrqSpinLock<TimerIndex> = IrqSpinLock::new(TimerIndex::new());

/// Registrations examined by [`notify_source`] (S893 evidence).
static EXAMINED: AtomicU64 = AtomicU64::new(0);
/// Due deadline entries examined by [`notify_timers`] (S893 evidence).
static TIMER_VISITS: AtomicU64 = AtomicU64::new(0);
/// Registrations examined by [`reschedule_timer`] (S934 evidence).
static TIMER_REARMS: AtomicU64 = AtomicU64::new(0);
/// Whole-table timer sorts (S934 evidence; zero after the registration/deadline split).
static TIMER_SORTS: AtomicU64 = AtomicU64::new(0);
/// Blocked waiters woken by the two notification paths (S893 evidence).
static WOKEN: AtomicU64 = AtomicU64::new(0);
/// [`EXAMINED`] at the previous process exit (the evidence delta base).
static EXAMINED_AT_EXIT: AtomicU64 = AtomicU64::new(0);
/// [`TIMER_VISITS`] at the previous process exit (the evidence delta base).
static TIMER_VISITS_AT_EXIT: AtomicU64 = AtomicU64::new(0);
/// [`WOKEN`] at the previous process exit (the evidence delta base).
static WOKEN_AT_EXIT: AtomicU64 = AtomicU64::new(0);
/// S934 evidence delta bases at the previous process exit.
static TIMER_VISITS_AT_934_EXIT: AtomicU64 = AtomicU64::new(0);
static TIMER_REARMS_AT_934_EXIT: AtomicU64 = AtomicU64::new(0);
static TIMER_SORTS_AT_934_EXIT: AtomicU64 = AtomicU64::new(0);
static WOKEN_AT_934_EXIT: AtomicU64 = AtomicU64::new(0);

/// Registrations probed by one `EVQ_WAIT` batch (S916 evidence).
static EVQ_PROBES: AtomicU64 = AtomicU64::new(0);
/// Process handle-table acquisitions by `EVQ_WAIT` readiness batches (S916 evidence).
static EVQ_LOOKUP_LOCKS: AtomicU64 = AtomicU64::new(0);
/// Usercopy calls made by `EVQ_WAIT` delivery (S916 evidence).
static EVQ_COPIES: AtomicU64 = AtomicU64::new(0);
/// Bytes offered to `EVQ_WAIT` usercopy (S916 evidence).
static EVQ_COPY_BYTES: AtomicU64 = AtomicU64::new(0);
/// Handle-table acquisitions in one generic close (S916 evidence).
static CLOSE_TABLE_LOCKS: AtomicU64 = AtomicU64::new(0);
/// Handle-close classifications (S916 evidence).
static CLOSE_CLASSIFIED: AtomicU64 = AtomicU64::new(0);
/// Watcher-index sweep calls during close (S916 evidence; zero after this ticket).
static CLOSE_INDEX_SWEEPS: AtomicU64 = AtomicU64::new(0);
/// Queue state visits during a handle close (S916 evidence).
static CLOSE_QUEUES_VISITED: AtomicU64 = AtomicU64::new(0);
/// Memberships detached by a handle close (S916 evidence).
static CLOSE_WATCHES_REMOVED: AtomicU64 = AtomicU64::new(0);

/// Snapshot of the `EVQ_WAIT` counters at the start of one wait.
#[derive(Clone, Copy)]
pub(crate) struct WaitCounters {
    probes: u64,
    locks: u64,
    copies: u64,
    bytes: u64,
    ready_growths: u64,
}

/// Snapshot of the close counters at the start of one close.
#[derive(Clone, Copy)]
pub(crate) struct CloseCounters {
    table_locks: u64,
    classified: u64,
    sweeps: u64,
    queues: u64,
    watches: u64,
}

/// Snapshot the wait counters before one `EVQ_WAIT` call.
pub(crate) fn wait_counters() -> WaitCounters {
    WaitCounters {
        probes: EVQ_PROBES.load(Ordering::Relaxed),
        locks: EVQ_LOOKUP_LOCKS.load(Ordering::Relaxed),
        copies: EVQ_COPIES.load(Ordering::Relaxed),
        bytes: EVQ_COPY_BYTES.load(Ordering::Relaxed),
        ready_growths: evq_core::ready_growths(),
    }
}

/// Print the counters one `EVQ_WAIT` call added when `s916-eventcheck` is on.
pub(crate) fn report_wait(process: u64, base: WaitCounters) {
    // S926: a wait that blocks over a source transition spans the IRQ-side activation, so a
    // non-zero ready-list growth here is an allocation under the queue lock on the IRQ path.
    if s926_evidence() {
        crate::kprintln!(
            "s926: wait pid={} growth={}",
            process,
            evq_core::ready_growths().saturating_sub(base.ready_growths)
        );
    }
    if !s916_evidence() {
        return;
    }
    crate::kprintln!(
        "s916: wait pid={} probes={} locks={} copies={} bytes={}",
        process,
        EVQ_PROBES
            .load(Ordering::Relaxed)
            .saturating_sub(base.probes),
        EVQ_LOOKUP_LOCKS
            .load(Ordering::Relaxed)
            .saturating_sub(base.locks),
        EVQ_COPIES
            .load(Ordering::Relaxed)
            .saturating_sub(base.copies),
        EVQ_COPY_BYTES
            .load(Ordering::Relaxed)
            .saturating_sub(base.bytes)
    );
}

/// Snapshot the close counters before one generic close.
pub(crate) fn close_counters() -> CloseCounters {
    CloseCounters {
        table_locks: CLOSE_TABLE_LOCKS.load(Ordering::Relaxed),
        classified: CLOSE_CLASSIFIED.load(Ordering::Relaxed),
        sweeps: CLOSE_INDEX_SWEEPS.load(Ordering::Relaxed),
        queues: CLOSE_QUEUES_VISITED.load(Ordering::Relaxed),
        watches: CLOSE_WATCHES_REMOVED.load(Ordering::Relaxed),
    }
}

/// Print the counters one generic close added when `s916-eventcheck` is on.
pub(crate) fn report_close(process: u64, base: CloseCounters) {
    if !s916_evidence() {
        return;
    }
    crate::kprintln!(
        "s916: close pid={} table_locks={} classified={} sweeps={} queues={} watches={}",
        process,
        CLOSE_TABLE_LOCKS
            .load(Ordering::Relaxed)
            .saturating_sub(base.table_locks),
        CLOSE_CLASSIFIED
            .load(Ordering::Relaxed)
            .saturating_sub(base.classified),
        CLOSE_INDEX_SWEEPS
            .load(Ordering::Relaxed)
            .saturating_sub(base.sweeps),
        CLOSE_QUEUES_VISITED
            .load(Ordering::Relaxed)
            .saturating_sub(base.queues),
        CLOSE_WATCHES_REMOVED
            .load(Ordering::Relaxed)
            .saturating_sub(base.watches)
    );
}

/// Count one `EVQ_WAIT` readiness probe.
pub(crate) fn note_collect_probe() {
    EVQ_PROBES.fetch_add(1, Ordering::Relaxed);
}

/// Count one `EVQ_WAIT` process handle-table acquisition.
pub(crate) fn note_collect_lock() {
    EVQ_LOOKUP_LOCKS.fetch_add(1, Ordering::Relaxed);
}

/// Count one generic-close process handle-table acquisition.
pub(crate) fn note_close_lock() {
    CLOSE_TABLE_LOCKS.fetch_add(1, Ordering::Relaxed);
}

/// Count one `EVQ_WAIT` record copy attempt.
pub(crate) fn note_copy(bytes: usize) {
    EVQ_COPIES.fetch_add(1, Ordering::Relaxed);
    EVQ_COPY_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
}

/// Insert one active deadline entry in deadline order.
fn insert_deadline(entries: &mut Vec<TimerDeadline>, entry: TimerDeadline) {
    let position = entries.partition_point(|queued| queued.deadline <= entry.deadline);
    entries.insert(position, entry);
}

/// Remove the active deadline entry owned by one registration.
///
/// Expiry removes the entry directly, so an already-latched registration has nothing to remove
/// here. Matching the exact identity keeps a rearm from touching another queue's entry with the
/// same deadline.
fn remove_deadline(entries: &mut Vec<TimerDeadline>, deadline: u64, watch: &TimerWatch) -> bool {
    let start = entries.partition_point(|queued| queued.deadline < deadline);
    let end = entries.partition_point(|queued| queued.deadline <= deadline);
    for position in start..end {
        let matches = entries.get(position).is_some_and(|queued| {
            queued.timer_key == watch.timer_key
                && queued.owner == watch.owner
                && queued.key == watch.key
                && queued.queue.as_ptr() == watch.queue.as_ptr()
        });
        if matches {
            entries.remove(position);
            return true;
        }
    }
    false
}

/// The `by_source` range holding every watcher of `source`.
fn source_range(index: &WatchIndex, source: u64) -> (usize, usize) {
    (
        index
            .by_source
            .partition_point(|watch| watch.source < source),
        index
            .by_source
            .partition_point(|watch| watch.source <= source),
    )
}

/// The `by_handle` range holding every queue watching `(owner, key)`.
fn handle_range(index: &WatchIndex, owner: u64, key: u32) -> (usize, usize) {
    (
        index
            .by_handle
            .partition_point(|watch| (watch.owner, watch.key) < (owner, key)),
        index
            .by_handle
            .partition_point(|watch| (watch.owner, watch.key) <= (owner, key)),
    )
}

/// Remove one membership from the source index, visiting only that source's range.
fn remove_source_membership(
    index: &mut WatchIndex,
    source: u64,
    queue: *const EventQueue,
    key: u32,
) {
    let (start, end) = source_range(index, source);
    let mut write = start;
    for read in start..end {
        let keep = index
            .by_source
            .get(read)
            .is_some_and(|watch| !(watch.queue.as_ptr() == queue && watch.key == key));
        if keep {
            if read != write && read < index.by_source.len() && write < index.by_source.len() {
                index.by_source.swap(read, write);
            }
            write = write.saturating_add(1);
        }
    }
    index.by_source.drain(write..end);
}

/// Insert one membership into both index directions.
fn insert_watch(
    index: &mut WatchIndex,
    queue: &Arc<EventQueue>,
    spec: &SourceSpec,
    handle: Handle,
) {
    let position = index
        .by_source
        .partition_point(|watch| watch.source < spec.key);
    index.by_source.insert(
        position,
        Watch {
            source: spec.key,
            queue: Arc::downgrade(queue),
            owner: queue.owner,
            key: handle.0,
        },
    );
    let position = index.by_handle.partition_point(|watch| {
        (watch.owner, watch.key, watch.source) < (queue.owner, handle.0, spec.key)
    });
    index.by_handle.insert(
        position,
        HandleWatch {
            owner: queue.owner,
            key: handle.0,
            source: spec.key,
            queue: Arc::downgrade(queue),
            timer: spec.timer.is_some(),
        },
    );
}

/// Remove a timer registration by queue identity and handle key, with its active deadline entry.
fn remove_timer_watch(queue: *const EventQueue, key: u32) {
    let mut index = TIMER_INDEX.lock();
    let mut position = 0;
    while let Some(watch) = index.registrations.get(position) {
        if watch.queue.as_ptr() != queue || watch.key != key {
            position = position.saturating_add(1);
            continue;
        }
        let watch = index.registrations.remove(position);
        if watch.deadline != 0 {
            remove_deadline(&mut index.deadlines, watch.deadline, &watch);
        }
    }
}

/// Register (or refresh) the watcher for one handle after `EVQ_CTL ADD` or `MOD`.
///
/// Membership and the source index entry are published in one ordered attach: the queue's own
/// state was added by the caller, the reverse index is inserted here, and the source level is
/// re-checked after publication. A transition before the re-check is observed by it; a transition
/// after it finds the registration and wakes the queue.
pub fn register_watch(
    process: &Arc<Process>,
    queue: &Arc<EventQueue>,
    spec: &SourceSpec,
    handle: Handle,
) {
    let queue_ptr = Arc::as_ptr(queue);
    let timer = spec.timer.is_some();
    let mut insert_timer = false;
    let mut replace_timer = false;
    {
        let mut index = WATCHES.lock();
        let (start, end) = handle_range(&index, queue.owner, handle.0);
        let existing = (start..end).find(|&position| {
            index
                .by_handle
                .get(position)
                .is_some_and(|watch| watch.queue.as_ptr() == queue_ptr)
        });
        match existing {
            Some(position) => {
                let same = index
                    .by_handle
                    .get(position)
                    .is_some_and(|watch| watch.source == spec.key && watch.timer == timer);
                if !same {
                    let old = index.by_handle.remove(position);
                    remove_source_membership(&mut index, old.source, queue_ptr, handle.0);
                    replace_timer = old.timer;
                    insert_watch(&mut index, queue, spec, handle);
                    insert_timer = timer;
                }
            }
            None => {
                insert_watch(&mut index, queue, spec, handle);
                insert_timer = timer;
            }
        }
    }
    if replace_timer {
        remove_timer_watch(queue_ptr, handle.0);
    }
    if insert_timer && let Some(timer) = &spec.timer {
        let timer_key = arc_key(timer);
        let deadline = timer.deadline();
        let mut index = TIMER_INDEX.lock();
        index.prune();
        let position = index
            .registrations
            .partition_point(|watch| watch.timer_key < timer_key);
        let watch = TimerWatch {
            timer: Arc::downgrade(timer),
            timer_key,
            queue: Arc::downgrade(queue),
            owner: queue.owner,
            key: handle.0,
            deadline,
        };
        let entry = (deadline != 0).then(|| TimerDeadline {
            timer: watch.timer.clone(),
            timer_key: watch.timer_key,
            queue: watch.queue.clone(),
            owner: watch.owner,
            key: watch.key,
            deadline,
        });
        index.registrations.insert(position, watch);
        if let Some(entry) = entry {
            insert_deadline(&mut index.deadlines, entry);
        }
    }
    // Attach barrier: close the gap between the queue-state add and the index publication.
    let table = process.handles.lock();
    let ready = queue
        .state
        .lock()
        .probe(handle.0, |raw| readiness_locked(&table, Handle(raw)));
    drop(table);
    if ready {
        wake_queue(queue);
    }
}

/// Remove one queue's registration after `EVQ_CTL DEL`.
///
/// This is the queue-local knote detach: only `queue`'s registration for `handle` is removed;
/// another queue owned by the same process keeps its own registration for the same source.
pub fn remove_watch(queue: &Arc<EventQueue>, handle: Handle) {
    let queue_ptr = Arc::as_ptr(queue);
    let mut timer = false;
    {
        let mut index = WATCHES.lock();
        let (start, end) = handle_range(&index, queue.owner, handle.0);
        let position = (start..end).find(|&position| {
            index
                .by_handle
                .get(position)
                .is_some_and(|watch| watch.queue.as_ptr() == queue_ptr)
        });
        if let Some(position) = position {
            let entry = index.by_handle.remove(position);
            remove_source_membership(&mut index, entry.source, queue_ptr, handle.0);
            timer = entry.timer;
        }
    }
    if timer {
        remove_timer_watch(queue_ptr, handle.0);
    }
}

/// Remove every registration for one process handle (the handle-close knote detach).
///
/// The handle index is searched once; an unwatched handle returns without touching the source or
/// timer indexes or any queue state. A watched handle detaches only the queues it actually
/// joined, then clears those queues' registrations.
pub fn remove_handle(owner: u64, handle: Handle) {
    CLOSE_CLASSIFIED.fetch_add(1, Ordering::Relaxed);
    let mut entries: [Option<HandleWatch>; MAX_QUEUES] = [const { None }; MAX_QUEUES];
    let mut count = 0usize;
    {
        let mut index = WATCHES.lock();
        let (start, end) = handle_range(&index, owner, handle.0);
        let mut remaining = end.saturating_sub(start);
        while remaining != 0 && count < MAX_QUEUES {
            let entry = index.by_handle.remove(start);
            remove_source_membership(&mut index, entry.source, entry.queue.as_ptr(), handle.0);
            if let Some(slot) = entries.get_mut(count) {
                *slot = Some(entry);
            }
            count = count.saturating_add(1);
            remaining = remaining.saturating_sub(1);
        }
        if remaining != 0 {
            CLOSE_INDEX_SWEEPS.fetch_add(1, Ordering::Relaxed);
        }
    }
    let mut queues: [Option<Arc<EventQueue>>; MAX_QUEUES] = [const { None }; MAX_QUEUES];
    let mut queue_count = 0usize;
    for entry in entries.iter().flatten() {
        if entry.timer {
            remove_timer_watch(entry.queue.as_ptr(), handle.0);
        }
        CLOSE_WATCHES_REMOVED.fetch_add(1, Ordering::Relaxed);
        if let Some(queue) = entry.queue.upgrade() {
            if queues.get(..queue_count).is_some_and(|seen| {
                seen.iter()
                    .flatten()
                    .any(|queued| Arc::ptr_eq(queued, &queue))
            }) {
                continue;
            }
            if let Some(slot) = queues.get_mut(queue_count) {
                *slot = Some(queue);
                queue_count = queue_count.saturating_add(1);
            }
        }
    }
    let mut removed = 0usize;
    for queue in queues.iter().flatten() {
        let mut state = queue.state.lock();
        let before = state.len();
        state.close(handle.0);
        removed = removed.saturating_add(before.saturating_sub(state.len()));
    }
    CLOSE_QUEUES_VISITED.fetch_add(queue_count as u64, Ordering::Relaxed);
    REMOVED_REGISTRATIONS.fetch_add(removed as u64, Ordering::Relaxed);
}

/// Drop every watcher owned by a process at exit.
pub fn remove_owner(owner: u64) {
    {
        let mut index = WATCHES.lock();
        index
            .by_source
            .retain(|watch| watch.owner != owner && watch.queue.strong_count() != 0);
        index
            .by_handle
            .retain(|watch| watch.owner != owner && watch.queue.strong_count() != 0);
    }
    {
        let mut index = TIMER_INDEX.lock();
        index.registrations.retain(|watch| {
            watch.owner != owner
                && watch.queue.strong_count() != 0
                && watch.timer.strong_count() != 0
        });
        index.deadlines.retain(|entry| {
            entry.owner != owner
                && entry.queue.strong_count() != 0
                && entry.timer.strong_count() != 0
        });
    }
}

/// Re-arm every timer registration of `timer` after its deadline changed (`TIMER_SET` or a
/// consumed period).
///
/// This is the NetBSD `callout_schedule_locked` shape: the persistent registration and its
/// active deadline entry are separate, so the rearm visits only this timer's registrations and
/// moves their single entries. It never sorts the global deadline table. Called from process
/// context, never from the interrupt path.
pub fn reschedule_timer(timer: &Arc<Timer>) {
    let timer_key = arc_key(timer);
    let deadline = timer.deadline();
    let mut index = TIMER_INDEX.lock();
    let (start, end) = index.timer_range(timer_key);
    TIMER_REARMS.fetch_add(end.saturating_sub(start) as u64, Ordering::Relaxed);
    let TimerIndex {
        registrations,
        deadlines,
    } = &mut *index;
    for position in start..end {
        let Some(watch) = registrations.get_mut(position) else {
            continue;
        };
        if watch.deadline == deadline {
            continue;
        }
        if watch.deadline != 0 {
            remove_deadline(deadlines, watch.deadline, watch);
        }
        let entry = (deadline != 0).then(|| TimerDeadline {
            timer: watch.timer.clone(),
            timer_key: watch.timer_key,
            queue: watch.queue.clone(),
            owner: watch.owner,
            key: watch.key,
            deadline,
        });
        watch.deadline = deadline;
        if let Some(entry) = entry {
            insert_deadline(deadlines, entry);
        }
    }
}

/// Wake the queue's single blocked waiter and count the successful wakeup.
fn wake_queue(queue: &Arc<EventQueue>) {
    if queue.waiters.wake_one(queue.owner, 0) != 0 {
        WOKEN.fetch_add(1, Ordering::Relaxed);
    }
}

/// Notify only the watchers of one source (`selnotify`).
///
/// The transition caller holds the source lock, exactly as the donor calls `selnotify` under the
/// object lock. This routine takes only the IRQ-safe watcher lock, the queue-state lock and the
/// wait-queue lock: it does not evaluate readiness and does not take a process handle table, so it
/// is safe from the timer and device-interrupt paths. It activates each matching membership on its
/// queue-local ready list, then wakes the queue. Only the sorted source range is examined;
/// unrelated subscriptions are never visited.
pub fn notify_source(source: u64) {
    // Activate each matching membership under the index lock, then wake outside it. Each queue
    // has one waiter at most; several handles of one queue on the same source wake it once.
    let mut ready: [Option<Arc<EventQueue>>; MAX_QUEUES] = [const { None }; MAX_QUEUES];
    let mut count = 0usize;
    {
        let watches = WATCHES.lock();
        let (start, end) = source_range(&watches, source);
        EXAMINED.fetch_add(end.saturating_sub(start) as u64, Ordering::Relaxed);
        for watch in watches.by_source.get(start..end).unwrap_or(&[]) {
            let Some(queue) = watch.queue.upgrade() else {
                continue;
            };
            queue.state.lock().activate(watch.key);
            if ready.get(..count).is_some_and(|seen| {
                seen.iter()
                    .flatten()
                    .any(|queued| Arc::ptr_eq(queued, &queue))
            }) {
                continue;
            }
            if let Some(slot) = ready.get_mut(count) {
                *slot = Some(queue);
                count = count.saturating_add(1);
            }
        }
    }
    for queue in ready.iter().flatten().take(count) {
        wake_queue(queue);
    }
}

/// User-event source notification (`selnotify` for a doorbell).
pub fn notify_event(source: &Arc<UserEvent>) {
    notify_source(arc_key(source));
}

/// Timer-tick notification: wake only the queues whose registered timer is expired.
///
/// The active deadline entries are deadline-ordered, so the tick takes only the due prefix and
/// never examines or sorts an idle timer. Removing a due entry does not touch its persistent
/// registration: the rearm after delivery or the next `TIMER_SET` still finds it (OpenBSD
/// `kern_event.c::filt_dotimerexpire` re-arms the same knote and only
/// `::filt_timerdetach` removes it). Wakeups happen after the index lock is released (NetBSD
/// `callout_softclock` runs the callback with the callout lock dropped).
pub fn notify_timers(now: u64) {
    let mut ready: [Option<Arc<EventQueue>>; MAX_QUEUES] = [const { None }; MAX_QUEUES];
    let mut count = 0usize;
    {
        let mut index = TIMER_INDEX.lock();
        let due = index
            .deadlines
            .partition_point(|entry| entry.deadline <= now);
        if due == 0 {
            return;
        }
        TIMER_VISITS.fetch_add(due as u64, Ordering::Relaxed);
        for entry in index.deadlines.drain(..due) {
            let Some(queue) = entry.queue.upgrade() else {
                continue;
            };
            queue.state.lock().activate(entry.key);
            if ready.get(..count).is_some_and(|seen| {
                seen.iter()
                    .flatten()
                    .any(|queued| Arc::ptr_eq(queued, &queue))
            }) {
                continue;
            }
            if let Some(slot) = ready.get_mut(count) {
                *slot = Some(queue);
                count = count.saturating_add(1);
            }
        }
    }
    for queue in ready.iter().flatten().take(count) {
        wake_queue(queue);
    }
}

/// Event registrations removed by the close hook.
///
/// The S38 evidence print reports the delta between process exits: a close path that forgets the
/// hook shows a short count.  Counting removed registrations (not hook calls) keeps the evidence
/// independent of unrelated handle closes such as a spawn's stack object.
static REMOVED_REGISTRATIONS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// [`REMOVED_REGISTRATIONS`] observed at the previous process exit (the evidence delta base).
static REMOVED_AT_EXIT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// True when the S38 close-hook evidence print is enabled (`s38-eventcheck` on the command line).
fn close_evidence() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s38-eventcheck" || token.starts_with("s38-eventcheck="))
}

/// True when the S39 aarch64-parity exit evidence is enabled (`s39-eventcheck`).
fn s39_evidence() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s39-eventcheck" || token.starts_with("s39-eventcheck="))
}

/// True when the S893 registration and timer counts are printed at process exit (`s893-eventcheck`).
fn s893_evidence() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s893-eventcheck" || token.starts_with("s893-eventcheck="))
}

/// True when the S916 ready-list and scoped-close counts are printed when enabled.
fn s916_evidence() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s916-eventcheck" || token.starts_with("s916-eventcheck="))
}

/// True when the S926 IRQ-side ready-list allocation counts are printed (`s926-eventcheck`).
fn s926_evidence() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s926-eventcheck" || token.starts_with("s926-eventcheck="))
}

/// True when the S934 registration/deadline counts are printed (`s934-eventcheck`).
fn s934_evidence() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s934-eventcheck" || token.starts_with("s934-eventcheck="))
}

/// Upgraded queue snapshot.  Allocation-free: the timer-interrupt path must not allocate, and the
/// same bound/pattern is reused by the close and exit hooks so they stay safe in any context.
///
/// Kept out of line: the 1 KiB array must live in this frame, never in a syscall-dispatch or
/// teardown frame (the kernel stacks have a narrow margin at the teardown evidence parses).
#[inline(never)]
fn queue_snapshot() -> [Option<Arc<EventQueue>>; MAX_QUEUES] {
    let mut queues: [Option<Arc<EventQueue>>; MAX_QUEUES] = [const { None }; MAX_QUEUES];
    let table = QUEUES.lock();
    for (slot, weak) in queues.iter_mut().zip(table.iter()) {
        *slot = weak.upgrade();
    }
    queues
}

/// Remove `handle` from every event queue owned by `process` and count its registration.
///
/// This is the event part of the close hook. The handle index finds only the queues that actually
/// watched this handle, so a handle with no registration does not sweep a source index or any
/// queue state.
#[inline(never)]
fn deregister(process: &Arc<crate::process::Process>, handle: raven_abi::types::Handle) {
    remove_handle(process.id, handle);
}

/// Close `handle` in `process` and run the close hook exactly once.
///
/// This is the single kernel-side close primitive: scheme-file and request-handle close,
/// thread-creation rollback and the process-exit sweep all use it, and the user `HANDLE_CLOSE`
/// path does too, so every close shares the same event hook. The handle is classified once under
/// the table lock; the IRQ and request side effects run after the close commits, so a stale handle
/// fails with `EBADF` and leaves every registration intact.
#[inline(never)]
pub fn close_handle(
    process: &Arc<crate::process::Process>,
    handle: raven_abi::types::Handle,
) -> Result<(), Errno> {
    let base = close_counters();
    let result = close_handle_inner(process, handle);
    report_close(process.id, base);
    result
}

#[inline(never)]
fn close_handle_inner(
    process: &Arc<crate::process::Process>,
    handle: raven_abi::types::Handle,
) -> Result<(), Errno> {
    note_close_lock();
    let (irq, request, memory) = {
        let mut table = process.handles.lock();
        #[cfg(target_arch = "x86_64")]
        let irq = match table.get(handle, raven_abi::types::Rights::NONE) {
            Ok(crate::process::handle::Object::Irq(irq)) => Some(Arc::clone(irq)),
            _ => None,
        };
        #[cfg(not(target_arch = "x86_64"))]
        let irq = Option::<Arc<crate::driver::irq::Irq>>::None;
        let request = match table.get(handle, raven_abi::types::Rights::NONE) {
            Ok(crate::process::handle::Object::SchemeRequest(request)) => Some(Arc::clone(request)),
            _ => None,
        };
        let memory = match table.get(handle, raven_abi::types::Rights::NONE) {
            Ok(crate::process::handle::Object::Memory(memory))
                if memory.has_release() && !memory.is_pager(process) =>
            {
                Some(Arc::clone(memory))
            }
            _ => None,
        };
        table.close(handle)?;
        (irq, request, memory)
    };
    if let Some(request) = request {
        // A server that closes the request capability cannot send the reply. Fail the client,
        // release the capture and drop the server's active-request record instead of leaving a
        // blocked client and a mapped slot until the server exits.
        request.fail(Errno::EIO);
        request
            .server
            .active_requests
            .lock()
            .retain(|item| !Arc::ptr_eq(item, &request));
        request.release_captures();
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(irq) = irq {
        irq.cancel_waiters(handle.0);
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = irq;
    deregister(process, handle);
    if let Some(memory) = memory {
        memory.remove_client_ref();
    }
    Ok(())
}

/// Process-exit close hook: drop every event registration owned by the dying process.
///
/// The teardown calls this before it replaces the handle table on every architecture.  Every
/// queue with this owner is cleared in one place, so no registration outlives the handle table
/// that keyed it and no waiter is left on a source whose process is gone.  The state lock is
/// released before the waiters are woken to keep the queue lock order (`state` before `waiters`)
/// one-way.
#[inline(never)]
pub fn on_process_exit(process: &Arc<crate::process::Process>) {
    remove_owner(process.id);
    let queues = queue_snapshot();
    let mut events = 0usize;
    let mut cleared = 0usize;
    let mut waiters = 0usize;
    for queue in queues.iter().flatten() {
        if queue.owner != process.id {
            continue;
        }
        let registrations = {
            let mut state = queue.state.lock();
            let count = state.len();
            *state = evq_core::Queue::new();
            count
        };
        queue.retired.store(true, Ordering::Release);
        unregister_queue(queue);
        events = events.saturating_add(registrations);
        cleared = cleared.saturating_add(1);
        waiters = waiters.saturating_add(usize::from(queue.waiting.swap(false, Ordering::AcqRel)));
        let _ = queue.waiters.wake_all();
    }
    let s38 = close_evidence();
    let s39 = s39_evidence();
    let s893 = s893_evidence();
    let s934 = s934_evidence();
    if !s38 && !s39 && !s893 && !s934 {
        return;
    }
    let total = queues
        .iter()
        .flatten()
        .map(|queue| queue.state.lock().len())
        .sum::<usize>();
    let closes = REMOVED_REGISTRATIONS.load(Ordering::Relaxed);
    let delta = closes.saturating_sub(REMOVED_AT_EXIT.swap(closes, Ordering::AcqRel));
    if s38 {
        crate::kprintln!(
            "s38: exit pid={} events={} cleared={} total={} removed={}",
            process.id,
            events,
            cleared,
            total,
            delta
        );
    }
    if s39 {
        crate::kprintln!(
            "s39: exit pid={} events={} cleared={} total={} waiters={}",
            process.id,
            events,
            cleared,
            total,
            waiters
        );
    }
    if s893 {
        let examined = EXAMINED.load(Ordering::Relaxed);
        let timer_visits = TIMER_VISITS.load(Ordering::Relaxed);
        let woken = WOKEN.load(Ordering::Relaxed);
        crate::kprintln!(
            "s893: exit pid={} events={} cleared={} examined={} timer_visits={} wakes={}",
            process.id,
            events,
            cleared,
            examined.saturating_sub(EXAMINED_AT_EXIT.swap(examined, Ordering::AcqRel)),
            timer_visits.saturating_sub(TIMER_VISITS_AT_EXIT.swap(timer_visits, Ordering::AcqRel)),
            woken.saturating_sub(WOKEN_AT_EXIT.swap(woken, Ordering::AcqRel))
        );
    }
    if s934 {
        let visits = TIMER_VISITS.load(Ordering::Relaxed);
        let rearms = TIMER_REARMS.load(Ordering::Relaxed);
        let sorts = TIMER_SORTS.load(Ordering::Relaxed);
        let woken = WOKEN.load(Ordering::Relaxed);
        crate::kprintln!(
            "s934: exit pid={} visits={} rearm_visits={} sorts={} wakes={}",
            process.id,
            visits.saturating_sub(TIMER_VISITS_AT_934_EXIT.swap(visits, Ordering::AcqRel)),
            rearms.saturating_sub(TIMER_REARMS_AT_934_EXIT.swap(rearms, Ordering::AcqRel)),
            sorts.saturating_sub(TIMER_SORTS_AT_934_EXIT.swap(sorts, Ordering::AcqRel)),
            woken.saturating_sub(WOKEN_AT_934_EXIT.swap(woken, Ordering::AcqRel))
        );
    }
}

impl UserEvent {
    /// Construct an unsignalled doorbell.
    pub const fn new() -> Self {
        Self {
            signalled: AtomicBool::new(false),
        }
    }

    /// Set the level and return whether this was a new transition.
    pub fn signal(&self) -> bool {
        !self.signalled.swap(true, Ordering::AcqRel)
    }

    /// Consume the reported doorbell level.
    #[allow(dead_code)] // EVQ_WAIT consumes the level after selecting this source.
    pub fn take(&self) -> bool {
        self.signalled.swap(false, Ordering::AcqRel)
    }

    /// Read the current level.
    pub fn ready(&self) -> bool {
        self.signalled.load(Ordering::Acquire)
    }
}
