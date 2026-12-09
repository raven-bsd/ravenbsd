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
use spin::Mutex;

use crate::process::handle::Object;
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
    pub state: Mutex<evq_core::Queue>,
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
            state: Mutex::new(evq_core::Queue::new()),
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
/// every call and is never cached. `EVQ_WAIT` calls it before publishing a waiter, after every
/// wake and for the final delivery scan, so drain, refill, window and hangup changes are observed
/// from current state. Per kind: a pipe end reports its ring state, a duplex endpoint its pair
/// state, a timer its deadline predicate, a user event/IRQ/process its level transition, and a
/// scheme server its queued-request level. A live scheme file has no synchronous kernel poll op,
/// so it reports 0 (see the arm below); the owning server answers the live level and the attached
/// doorbell only wakes the waiter. Called from process context, never from the timer interrupt.
pub(crate) fn readiness(process: &Arc<Process>, handle: Handle) -> u32 {
    let table = process.handles.lock();
    // Poll observes a source, it does not read or write it. Every end is therefore pollable
    // with the handle alone: a pipe write end carries WRITE, a write-only pty/duplex carries
    // WRITE, and a READ-gated lookup would return EACCES before the readiness arm (K548).
    if let Ok(Object::Pipe(end)) = table.get(handle, Rights::NONE) {
        return end.readiness();
    }
    match table.get(handle, Rights::NONE) {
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

/// One timer watch: the timer is needed when the deadline expires to apply the level predicate
/// without a source lock.
///
/// `deadline` is the cached absolute deadline (`0` when disarmed, or when expiry latched the
/// entry until rearm). The table is deadline-ordered, so the tick visits only the due prefix and
/// an idle timer is not examined on every tick.
struct TimerWatch {
    timer: Weak<Timer>,
    queue: Weak<EventQueue>,
    owner: u64,
    key: u32,
    deadline: u64,
}

/// Registered source watchers, sorted by source key (`struct selinfo` list).
static WATCHES: IrqSpinLock<Vec<Watch>> = IrqSpinLock::new(Vec::new());
/// Timer watchers, sorted by cached deadline with disarmed entries last.
static TIMER_WATCHES: IrqSpinLock<Vec<TimerWatch>> = IrqSpinLock::new(Vec::new());

/// Registrations examined by [`notify_source`] (S893 evidence).
static EXAMINED: AtomicU64 = AtomicU64::new(0);
/// Timer registrations examined by [`notify_timers`] (S893 evidence).
static TIMER_VISITS: AtomicU64 = AtomicU64::new(0);
/// Blocked waiters woken by the two notification paths (S893 evidence).
static WOKEN: AtomicU64 = AtomicU64::new(0);
/// [`EXAMINED`] at the previous process exit (the evidence delta base).
static EXAMINED_AT_EXIT: AtomicU64 = AtomicU64::new(0);
/// [`TIMER_VISITS`] at the previous process exit (the evidence delta base).
static TIMER_VISITS_AT_EXIT: AtomicU64 = AtomicU64::new(0);
/// [`WOKEN`] at the previous process exit (the evidence delta base).
static WOKEN_AT_EXIT: AtomicU64 = AtomicU64::new(0);

/// Order active deadlines first, disarmed entries last.
fn deadline_order(deadline: u64) -> u64 {
    if deadline == 0 { u64::MAX } else { deadline }
}

/// Whether `watch` is the registration of `queue` for `key`.
fn is_queue_key(
    watch_queue: &Weak<EventQueue>,
    watch_key: u32,
    queue: &Arc<EventQueue>,
    key: u32,
) -> bool {
    watch_key == key
        && watch_queue
            .upgrade()
            .is_some_and(|registered| Arc::ptr_eq(&registered, queue))
}

/// Register (or refresh) the watcher for one handle after `EVQ_CTL ADD`.
///
/// Membership and the source index entry are published in one ordered attach: the queue's own
/// state was added by the caller, the reverse index is inserted here, and the source level is
/// re-checked after publication. A transition before the re-check is observed by it; a transition
/// after it finds the registration and wakes the queue. A re-registration of the same
/// queue/handle replaces the entry instead of aliasing it.
pub fn register_watch(
    process: &Arc<Process>,
    queue: &Arc<EventQueue>,
    spec: &SourceSpec,
    handle: Handle,
) {
    {
        let mut watches = WATCHES.lock();
        watches.retain(|watch| watch.queue.strong_count() != 0);
        watches.retain(|watch| !is_queue_key(&watch.queue, watch.key, queue, handle.0));
        let index = watches.partition_point(|watch| watch.source < spec.key);
        watches.insert(
            index,
            Watch {
                source: spec.key,
                queue: Arc::downgrade(queue),
                owner: queue.owner,
                key: handle.0,
            },
        );
    }
    if let Some(timer) = &spec.timer {
        let mut timers = TIMER_WATCHES.lock();
        timers.retain(|watch| watch.queue.strong_count() != 0 && watch.timer.strong_count() != 0);
        timers.retain(|watch| !is_queue_key(&watch.queue, watch.key, queue, handle.0));
        let deadline = timer.deadline();
        let index = timers
            .partition_point(|watch| deadline_order(watch.deadline) <= deadline_order(deadline));
        timers.insert(
            index,
            TimerWatch {
                timer: Arc::downgrade(timer),
                queue: Arc::downgrade(queue),
                owner: queue.owner,
                key: handle.0,
                deadline,
            },
        );
    }
    // Attach barrier: close the gap between the queue-state add and the index publication.
    let ready = queue
        .state
        .lock()
        .has_ready(|raw| readiness(process, Handle(raw)));
    if ready {
        wake_queue(queue);
    }
}

/// Remove one queue's registration after `EVQ_CTL DEL`.
///
/// This is the queue-local knote detach: only `queue`'s registration for `handle` is removed;
/// another queue owned by the same process keeps its own registration for the same source.
pub fn remove_watch(queue: &Arc<EventQueue>, handle: Handle) {
    WATCHES
        .lock()
        .retain(|watch| !is_queue_key(&watch.queue, watch.key, queue, handle.0));
    TIMER_WATCHES
        .lock()
        .retain(|watch| !is_queue_key(&watch.queue, watch.key, queue, handle.0));
}

/// Remove every registration for one process handle (the handle-close knote detach).
pub fn remove_handle(owner: u64, handle: Handle) {
    WATCHES
        .lock()
        .retain(|watch| !(watch.owner == owner && watch.key == handle.0));
    TIMER_WATCHES
        .lock()
        .retain(|watch| !(watch.owner == owner && watch.key == handle.0));
}

/// Drop every watcher owned by a process at exit.
pub fn remove_owner(owner: u64) {
    WATCHES.lock().retain(|watch| watch.owner != owner);
    TIMER_WATCHES.lock().retain(|watch| watch.owner != owner);
}

/// Re-arm every timer watch of `timer` after its deadline changed (`TIMER_SET` or a consumed
/// period).
///
/// This is the NetBSD `callout_schedule_locked` shape: the cached deadline moves with the timer
/// and the ordered list is restored, so a latched expiry is only revisited once the timer itself
/// transitions again. Called from process context, never from the interrupt path.
pub fn reschedule_timer(timer: &Arc<Timer>) {
    let deadline = timer.deadline();
    let mut timers = TIMER_WATCHES.lock();
    timers.retain(|watch| watch.queue.strong_count() != 0 && watch.timer.strong_count() != 0);
    for watch in timers.iter_mut() {
        if watch
            .timer
            .upgrade()
            .is_some_and(|registered| Arc::ptr_eq(&registered, timer))
        {
            watch.deadline = deadline;
        }
    }
    timers.sort_unstable_by_key(|watch| deadline_order(watch.deadline));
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
/// object lock. This routine takes only the IRQ-safe watcher lock and the wait-queue lock: it does
/// not evaluate readiness and does not take a process handle table, so it is safe from the timer
/// and device-interrupt paths. A waiter that has not slept yet re-scans; a blocked waiter is woken.
/// Only the sorted source range is examined; unrelated subscriptions are never visited.
pub fn notify_source(source: u64) {
    // Copy the matching queues under the table lock, then wake outside it. Each queue has one
    // waiter at most; a queue with several handles on the same source is woken once.
    let mut ready: [Option<Arc<EventQueue>>; MAX_QUEUES] = [const { None }; MAX_QUEUES];
    let mut count = 0usize;
    {
        let watches = WATCHES.lock();
        let start = watches.partition_point(|watch| watch.source < source);
        let end = watches.partition_point(|watch| watch.source <= source);
        EXAMINED.fetch_add(end.saturating_sub(start) as u64, Ordering::Relaxed);
        for watch in watches.get(start..end).unwrap_or(&[]) {
            let Some(queue) = watch.queue.upgrade() else {
                continue;
            };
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
/// The table is deadline-ordered and the timer deadline is atomic, so this runs from the tick
/// without a source lock. Only the due prefix is examined: an idle timer stays in the list but is
/// not visited on every BSP tick. Expiry latches the scheduled deadline only; the registration
/// itself survives, so the rearm after delivery or the next `TIMER_SET` still finds it (OpenBSD
/// `kern_event.c::filt_dotimerexpire` re-arms the same knote and only
/// `::filt_timerdetach` removes it). A latched entry sorts after every armed entry and
/// [`reschedule_timer`] restores its deadline, so one expiry wakes a queue once. Wakeups happen
/// after the table lock is released (NetBSD `callout_softclock` runs the callback with the
/// callout lock dropped).
pub fn notify_timers(now: u64) {
    let mut ready: [Option<Arc<EventQueue>>; MAX_QUEUES] = [const { None }; MAX_QUEUES];
    let mut count = 0usize;
    {
        let mut timers = TIMER_WATCHES.lock();
        let due = timers.partition_point(|watch| watch.deadline != 0 && watch.deadline <= now);
        if due == 0 {
            return;
        }
        TIMER_VISITS.fetch_add(due as u64, Ordering::Relaxed);
        for watch in timers.iter_mut().take(due) {
            // Latch the deadline, not the registration. Dropping the entry here is what lost the
            // second periodic period and every `TIMER_SET` after a first expiry: rearm had no
            // entry left to update.
            watch.deadline = 0;
            let Some(queue) = watch.queue.upgrade() else {
                continue;
            };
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
        // The latched prefix is no longer deadline-ordered. Restore the order that the next tick's
        // due-prefix search and `register_watch`'s insertion rely on; an armed entry after the
        // latched ones must still be found.
        timers.sort_unstable_by_key(|watch| deadline_order(watch.deadline));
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
/// This is the event part of the close hook.  It is idempotent by construction (`Queue::close` is
/// a retain over the key), so a handle with no registration is a no-op and one successful close
/// can never deregister another close's key.
#[inline(never)]
fn deregister(process: &Arc<crate::process::Process>, handle: raven_abi::types::Handle) {
    remove_handle(process.id, handle);
    let queues = queue_snapshot();
    let mut removed = 0usize;
    for queue in queues.iter().flatten() {
        if queue.owner == process.id {
            let mut state = queue.state.lock();
            let before = state.len();
            state.close(handle.0);
            removed = removed.saturating_add(before.saturating_sub(state.len()));
        }
    }
    REMOVED_REGISTRATIONS.fetch_add(removed as u64, core::sync::atomic::Ordering::Relaxed);
}

/// Close `handle` in `process` and run the close hook exactly once.
///
/// This is the single kernel-side close primitive: scheme-file and request-handle close,
/// thread-creation rollback and the process-exit sweep all use it, and the user `HANDLE_CLOSE`
/// path does too, so every close shares the same event hook.  The IRQ object is
/// captured before the close so a blocked `IRQ_WAIT` can be cancelled when the caller has the
/// process context; the event registrations are removed only after the close commits, so a stale
/// handle fails with `EBADF` and leaves every registration intact.
#[inline(never)]
pub fn close_handle(
    process: &Arc<crate::process::Process>,
    handle: raven_abi::types::Handle,
) -> Result<(), Errno> {
    #[cfg(target_arch = "x86_64")]
    let irq = {
        let table = process.handles.lock();
        match table.get(handle, raven_abi::types::Rights::NONE) {
            Ok(crate::process::handle::Object::Irq(irq)) => Some(Arc::clone(irq)),
            _ => None,
        }
    };
    let request = {
        let table = process.handles.lock();
        match table.get(handle, raven_abi::types::Rights::NONE) {
            Ok(crate::process::handle::Object::SchemeRequest(request)) => Some(Arc::clone(request)),
            _ => None,
        }
    };
    process.handles.lock().close(handle)?;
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
    deregister(process, handle);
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
    if !s38 && !s39 && !s893 {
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
