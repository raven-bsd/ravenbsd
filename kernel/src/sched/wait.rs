// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Wait queues built on the scheduler's block/wake primitives.
//!
//! A waiter carries the key it waits for, so one 256-bucket futex table can share queues without
//! mixing addresses in the same bucket. `enqueue_if` evaluates its condition under the queue
//! lock, which is what makes the futex check-and-enqueue sequence atomic against a waker.
//!
//! Lock order: a wait-queue lock is never held while taking the run-queue lock. `wake` removes
//! entries under the bucket lock, releases it, and only then calls [`super::wake`].
//!
//! The futex/syscall path only exists on x86-64 today; aarch64 compiles the module for S14c and
//! does not yet call it.

#![allow(dead_code)]

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};

use raven_abi::errno::Errno;

use super::thread::Thread;
use crate::sync::IrqSpinLock;

/// Exact current-queue membership of a waiter that must unlink itself.
///
/// The queue pointer is published under the queue lock when the waiter is enqueued and updated
/// under both queue locks when a requeue moves it (FreeBSD `kern_umtx.c::umtxq_insert_queue`/
/// `::umtxq_remove_queue` keeps `uq_cur_queue` the same way). A completion therefore locks one
/// queue, not the whole bucket table.
pub struct WaitLink {
    queue: AtomicPtr<WaitQueue>,
    space: AtomicU64,
    addr: AtomicU64,
}

impl WaitLink {
    /// Create a link for the initial `(space, addr)` key; nothing is queued yet.
    pub fn new(space: u64, addr: u64) -> Self {
        Self {
            queue: AtomicPtr::new(ptr::null_mut()),
            space: AtomicU64::new(space),
            addr: AtomicU64::new(addr),
        }
    }

    /// Re-arm this link for a new wait on `(space, addr)`; nothing is queued yet.
    ///
    /// A reused thread record keeps its link for the thread lifetime. FreeBSD
    /// `kern_umtx.c::umtx_thread_alloc` reuses `td_umtxq` the same way; the queue
    /// pointer is cleared before the next `umtxq_insert_queue`.
    pub fn reset(&self, space: u64, addr: u64) {
        self.queue.store(ptr::null_mut(), Ordering::Release);
        self.space.store(space, Ordering::Release);
        self.addr.store(addr, Ordering::Release);
    }

    /// Publish the queue and key this waiter is currently on.
    fn publish(&self, queue: &WaitQueue, space: u64, addr: u64) {
        self.space.store(space, Ordering::Release);
        self.addr.store(addr, Ordering::Release);
        self.queue.store(
            queue as *const WaitQueue as *mut WaitQueue,
            Ordering::Release,
        );
    }

    /// Current address-space key of this waiter.
    pub fn space(&self) -> u64 {
        self.space.load(Ordering::Acquire)
    }

    /// Current futex address (or object offset) of this waiter.
    pub fn addr(&self) -> u64 {
        self.addr.load(Ordering::Acquire)
    }

    /// Remove this waiter from its current queue, returning the number of queue locks taken and
    /// whether an entry was found.
    ///
    /// The current queue is read, then locked, then re-checked: a requeue that moves the entry
    /// needs the queue lock and updates the pointer before releasing it, so once the pointer still
    /// names the locked queue the single removal is authoritative.
    pub fn unlink(&self) -> (usize, bool) {
        let mut locks = 0usize;
        loop {
            let queue = self.queue.load(Ordering::Acquire);
            if queue.is_null() {
                return (locks, false);
            }
            // SAFETY: only `WaitQueue` statics (futex buckets) or queues outliving their waiters
            // publish themselves here; the pointer is cleared only when the queue drops, and a
            // waiter still inside `unlink` keeps the wait in progress.
            let queue = unsafe { &*queue };
            let mut waiters = queue.waiters.lock();
            locks = locks.saturating_add(1);
            if !ptr::eq(
                self.queue.load(Ordering::Acquire) as *const WaitQueue,
                queue as *const WaitQueue,
            ) {
                drop(waiters);
                continue;
            }
            let before = waiters.len();
            waiters.retain(|waiter| {
                waiter
                    .link
                    .as_ref()
                    .is_none_or(|link| !ptr::eq(Arc::as_ptr(link), self))
            });
            return (locks, waiters.len() != before);
        }
    }
}

/// One blocked thread and the address space/address pair it waits on.
pub struct Waiter {
    /// Address-space id (process id for private futexes).
    pub space: u64,
    /// Futex address.
    pub addr: u64,
    /// The blocked thread.
    pub thread: Arc<Thread>,
    /// Exact membership for a waiter that unlinks itself (futex waits).
    link: Option<Arc<WaitLink>>,
}

/// A FIFO wait queue.
pub struct WaitQueue {
    waiters: IrqSpinLock<Vec<Waiter>>,
    /// Global intrusive list of live queues, used to purge a dying thread's entries.
    next: AtomicPtr<WaitQueue>,
    /// True while this queue is on the global list.
    listed: AtomicBool,
}

/// Head of the global queue list and its mutation lock.
static QUEUE_HEAD: AtomicPtr<WaitQueue> = AtomicPtr::new(ptr::null_mut());
static QUEUE_LOCK: IrqSpinLock<()> = IrqSpinLock::new(());

impl WaitQueue {
    /// Create an empty queue.
    pub const fn new() -> Self {
        Self {
            waiters: IrqSpinLock::new(Vec::new()),
            next: AtomicPtr::new(ptr::null_mut()),
            listed: AtomicBool::new(false),
        }
    }

    /// Register this queue for the exit-time purge (idempotent, allocation-free).
    fn register(&self) {
        let _guard = QUEUE_LOCK.lock();
        if self.listed.swap(true, Ordering::AcqRel) {
            return;
        }
        let head = QUEUE_HEAD.load(Ordering::Acquire);
        self.next.store(head, Ordering::Release);
        QUEUE_HEAD.store(
            self as *const WaitQueue as *mut WaitQueue,
            Ordering::Release,
        );
    }

    /// Remove every entry for `thread_id` from every live queue.
    ///
    /// A direct `sched::wake` (signal kick, thread-handle wake) can leave the waiter's entry
    /// behind; the queue owns the `Arc<Thread>`, so the entry would outlive the thread and hold
    /// its process. FreeBSD `kern_sleepq.c:sleepq_remove`/`sleepq_abort` removes the thread from
    /// its sleep queue at exit; this is the equivalent over all Raven wait queues.
    pub fn purge_thread(thread_id: u64) {
        let _guard = QUEUE_LOCK.lock();
        let mut queue = QUEUE_HEAD.load(Ordering::Acquire);
        while !queue.is_null() {
            // SAFETY: the registry lock keeps every listed queue alive until its Drop unlinks
            // it under the same lock.
            let current = unsafe { &*queue };
            current.remove_thread(thread_id);
            queue = current.next.load(Ordering::Acquire);
        }
    }

    /// Wake and remove every waiter whose **thread** belongs to `process_id`.
    ///
    /// Object queues (pipe, duplex, pager, IRQ, event, console, record lock) key their entries by
    /// an object id, not by the process id that `wake_process` matches, so the process sweep must
    /// select on `waiter.thread.process.id`. Removing the entry drops the queue's `Arc<Thread>`;
    /// the `EIO` wake makes the terminal thread run its normal exit path.
    pub fn wake_threads_of_process(&self, process_id: u64) -> usize {
        let mut count = 0usize;
        loop {
            let waiter = {
                let mut waiters = self.waiters.lock();
                waiters
                    .iter()
                    .position(|waiter| waiter.thread.process.id == process_id)
                    .map(|index| waiters.remove(index).thread)
            };
            let Some(thread) = waiter else {
                break;
            };
            if super::wake(thread, None, Errno::EIO.to_ret()) {
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Wake and remove every waiter of `process_id` from every live queue.
    ///
    /// This is the object-queue half of process teardown: a thread can be blocked on a queue
    /// inside a pipe, duplex or memory object that is no longer in the dying handle table (the
    /// syscall frame is the last owner). The queue registry reaches it; the wait-queue entry is
    /// removed and the thread is woken with `EIO` so it runs the terminal exit path.
    pub fn wake_all_queues_for_process(process_id: u64) -> usize {
        let _guard = QUEUE_LOCK.lock();
        let mut count = 0usize;
        let mut queue = QUEUE_HEAD.load(Ordering::Acquire);
        while !queue.is_null() {
            // SAFETY: the registry lock keeps every listed queue alive until its Drop unlinks
            // it under the same lock.
            let current = unsafe { &*queue };
            count = count.saturating_add(current.wake_threads_of_process(process_id));
            queue = current.next.load(Ordering::Acquire);
        }
        count
    }

    /// Called while an IPC request is still private to the submitting client.
    pub(crate) fn reserve_waiter(&self) -> Result<(), Errno> {
        self.waiters
            .lock()
            .try_reserve_exact(1)
            .map_err(|_| Errno::ENOMEM)
    }

    /// Enqueue the current thread for `key` when `condition` returns true.
    ///
    /// The condition runs while the queue lock is held and may read user memory through the
    /// fault-safe usercopy layer. A false result enqueues nothing (`-EAGAIN` for futex).
    pub fn enqueue_if(
        &self,
        space: u64,
        addr: u64,
        condition: impl FnOnce() -> Result<bool, Errno>,
    ) -> Result<bool, Errno> {
        self.enqueue_inner(space, addr, None, true, condition)
    }

    /// Enqueue the current thread with an exact membership link.
    ///
    /// A linked waiter unlinks itself through [`WaitLink`] and is not added to the global
    /// dying-thread purge list: the futex registry owns its removal, so the ordinary exit purge
    /// no longer walks the 256 futex buckets.
    pub fn enqueue_if_linked(
        &self,
        space: u64,
        addr: u64,
        link: &Arc<WaitLink>,
        condition: impl FnOnce() -> Result<bool, Errno>,
    ) -> Result<bool, Errno> {
        self.enqueue_inner(space, addr, Some(link), false, condition)
    }

    fn enqueue_inner(
        &self,
        space: u64,
        addr: u64,
        link: Option<&Arc<WaitLink>>,
        register: bool,
        condition: impl FnOnce() -> Result<bool, Errno>,
    ) -> Result<bool, Errno> {
        let thread = super::current_thread().ok_or(Errno::ESRCH)?;
        if register {
            self.register();
        }
        crate::sched::smp::percpu::note_wait_phase(1);
        let mut waiters = self.waiters.lock();
        crate::sched::smp::percpu::note_wait_phase(2);
        let queued = match condition() {
            Ok(queued) => queued,
            Err(error) => {
                drop(waiters);
                crate::sched::smp::percpu::note_wait_phase(0);
                return Err(error);
            }
        };
        if !queued {
            drop(waiters);
            crate::sched::smp::percpu::note_wait_phase(0);
            return Ok(false);
        }
        crate::sched::smp::percpu::note_wait_phase(3);
        if waiters.try_reserve(1).is_err() {
            drop(waiters);
            crate::sched::smp::percpu::note_wait_phase(0);
            return Err(Errno::ENOMEM);
        }
        if let Some(link) = link {
            link.publish(self, space, addr);
        }
        waiters.push(Waiter {
            space,
            addr,
            thread,
            link: link.cloned(),
        });
        drop(waiters);
        crate::sched::smp::percpu::note_wait_phase(0);
        Ok(true)
    }

    /// Wake up to `max` waiters for `(space, addr)`, returning how many actually woke.
    ///
    /// Allocation-free: the teardown and fault paths wake waiters on a bounded kernel stack, so
    /// this removes at most `max` matching entries one at a time and never builds a temporary
    /// `Vec`.  The wait-queue lock is released before the scheduler lock, preserving the usual
    /// wait-queue-to-scheduler order.
    pub fn wake(&self, space: u64, addr: u64, max: usize) -> usize {
        self.wake_counted(space, addr, max).0
    }

    /// [`Self::wake`] with the queue occupancy and the number of entries inspected.
    ///
    /// The diagnostic (`s905-trace`) uses the counts to show that a shared bucket
    /// scans every colliding waiter; production wake paths ignore them.
    pub fn wake_counted(&self, space: u64, addr: u64, max: usize) -> (usize, usize, usize) {
        let mut matched = 0usize;
        let mut count = 0usize;
        let mut inspected = 0usize;
        let mut occupancy = 0usize;
        while matched < max {
            crate::sched::smp::percpu::note_wait_phase(10);
            let waiter = {
                let mut waiters = self.waiters.lock();
                occupancy = occupancy.max(waiters.len());
                crate::sched::smp::percpu::note_wait_phase(11);
                waiters
                    .iter()
                    .position(|waiter| {
                        inspected = inspected.saturating_add(1);
                        waiter.space == space && waiter.addr == addr
                    })
                    .map(|index| waiters.remove(index).thread)
            };
            let Some(thread) = waiter else {
                break;
            };
            matched = matched.saturating_add(1);
            crate::sched::smp::percpu::note_wait_phase(12);
            if super::wake(thread, None, 0) {
                count = count.saturating_add(1);
            }
        }
        crate::sched::smp::percpu::note_wait_phase(0);
        (count, inspected, occupancy)
    }

    /// Wake up to `wake` waiters for `source`, then move up to `max` of the rest to
    /// `destination`'s key, returning the number woken plus requeued.
    ///
    /// This is FreeBSD `umtxq_requeue`/NetBSD `futex_wake`: take both queue locks in address
    /// order, remove the woken threads and move the rest while the locks are held, then wake the
    /// removed threads after releasing them. A concurrent wake therefore either sees the waiter
    /// before the move or after it, never in both queues and never lost.
    pub fn requeue(
        &self,
        source: (u64, u64),
        destination: &WaitQueue,
        destination_key: (u64, u64),
        wake: usize,
        max: usize,
    ) -> usize {
        let mut woken: Vec<Arc<Thread>> = Vec::new();
        let requeued = if ptr::eq(self, destination) {
            let mut waiters = self.waiters.lock();
            requeue_in_place(
                self,
                &mut waiters,
                source,
                destination_key,
                wake,
                max,
                &mut woken,
            )
        } else if (self as *const WaitQueue) < (destination as *const WaitQueue) {
            let mut first = self.waiters.lock();
            let mut second = destination.waiters.lock();
            requeue_move(
                destination,
                &mut first,
                &mut second,
                source,
                destination_key,
                wake,
                max,
                &mut woken,
            )
        } else {
            let mut first = destination.waiters.lock();
            let mut second = self.waiters.lock();
            requeue_move(
                destination,
                &mut second,
                &mut first,
                source,
                destination_key,
                wake,
                max,
                &mut woken,
            )
        };
        let woken_count = woken.len();
        for thread in woken {
            let _ = super::wake(thread, None, 0);
        }
        woken_count.saturating_add(requeued)
    }

    /// Wake one waiter for a key without allocating temporary storage.
    ///
    /// Event queues allow exactly one blocking waiter, and timer interrupt delivery must not
    /// allocate.  The waiter is removed before scheduler state is touched, preserving the usual
    /// wait-queue-to-scheduler lock order.
    pub fn wake_one(&self, space: u64, addr: u64) -> usize {
        let waiter = {
            let mut waiters = self.waiters.lock();
            waiters
                .iter()
                .position(|waiter| waiter.space == space && waiter.addr == addr)
                .map(|index| waiters.remove(index).thread)
        };
        if let Some(thread) = waiter {
            usize::from(super::wake(thread, None, 0))
        } else {
            0
        }
    }

    /// Wake every waiter, returning how many actually woke.
    ///
    /// Allocation-free for the same reason as [`Self::wake`]: `PendingRequest::complete` runs
    /// from process teardown, including the page-fault path, and the old temporary
    /// `Vec<Arc<Thread>>` was the deepest allocation that overflowed the kernel stack.
    #[allow(dead_code)] // used by PROC_WAIT in S24
    pub fn wake_all(&self) -> usize {
        let mut count = 0usize;
        loop {
            let waiter = {
                let mut waiters = self.waiters.lock();
                waiters.pop().map(|waiter| waiter.thread)
            };
            let Some(thread) = waiter else {
                break;
            };
            if super::wake(thread, None, 0) {
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Key of the oldest registered waiter (K391 diagnostic).
    pub fn first_key(&self) -> Option<(u64, u64)> {
        self.waiters
            .lock()
            .first()
            .map(|waiter| (waiter.space, waiter.addr))
    }

    /// Remove a stale waiter after its timeout won the race.
    pub fn remove(&self, space: u64, addr: u64, thread_id: u64) {
        let mut waiters = self.waiters.lock();
        let mut index = 0usize;
        while index < waiters.len() {
            let stale = waiters.get(index).is_some_and(|waiter| {
                waiter.space == space && waiter.addr == addr && waiter.thread.id == thread_id
            });
            if stale {
                let _ = waiters.remove(index);
            } else {
                index = index.saturating_add(1);
            }
        }
    }

    /// Drop every waiter belonging to `thread_id` without waking it.
    ///
    /// Used by thread exit, where the thread is already leaving the scheduler. Returns true when
    /// the queue held an entry for the thread.
    pub fn remove_thread(&self, thread_id: u64) -> bool {
        let mut waiters = self.waiters.lock();
        let before = waiters.len();
        waiters.retain(|waiter| waiter.thread.id != thread_id);
        waiters.len() != before
    }

    /// True when `thread_id` still has an entry on this queue (S36 holder diagnostic).
    pub fn contains_thread(&self, thread_id: u64) -> bool {
        self.waiters
            .lock()
            .iter()
            .any(|waiter| waiter.thread.id == thread_id)
    }

    /// Non-blocking [`Self::contains_thread`] for the metrics-thread census.
    pub fn try_contains_thread(&self, thread_id: u64) -> Option<bool> {
        let waiters = self.waiters.try_lock()?;
        Some(waiters.iter().any(|waiter| waiter.thread.id == thread_id))
    }

    /// Wake every waiter belonging to `process_id` with `EIO` and remove it from the queue.
    ///
    /// Used by process teardown for blocked sibling threads.  Removing without waking (the old
    /// `remove_process` behaviour) left the thread, its kernel stack and its local object
    /// references alive forever; waking it lets `block_current` observe `process.exiting` and
    /// run the normal exit path.  The wait-queue lock is released before the scheduler lock, so
    /// the usual queue-to-scheduler order is preserved.
    pub fn wake_process(&self, process_id: u64) -> usize {
        let mut count = 0usize;
        loop {
            let thread = {
                let mut waiters = self.waiters.lock();
                waiters
                    .iter()
                    .position(|waiter| waiter.thread.process.id == process_id)
                    .map(|index| waiters.remove(index).thread)
            };
            let Some(thread) = thread else {
                break;
            };
            if super::wake(thread, None, Errno::EIO.to_ret()) {
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Wake waiters of `process_id` on a private key in `[start, end)` with `EFAULT`.
    pub fn wake_private_range(&self, process_id: u64, start: u64, end: u64) -> usize {
        let mut count = 0usize;
        loop {
            let waiter = {
                let mut waiters = self.waiters.lock();
                waiters
                    .iter()
                    .position(|waiter| {
                        waiter.space == process_id
                            && waiter.thread.process.id == process_id
                            && waiter.addr >= start
                            && waiter.addr < end
                    })
                    .map(|index| waiters.remove(index).thread)
            };
            let Some(thread) = waiter else {
                break;
            };
            if super::wake(thread, None, Errno::EFAULT.to_ret()) {
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Wake waiters of `process_id` on a shared object/offset range with `EFAULT`.
    pub fn wake_shared_range(
        &self,
        process_id: u64,
        object_space: u64,
        start: u64,
        end: u64,
    ) -> usize {
        let mut count = 0usize;
        loop {
            let waiter = {
                let mut waiters = self.waiters.lock();
                waiters
                    .iter()
                    .position(|waiter| {
                        waiter.space == object_space
                            && waiter.thread.process.id == process_id
                            && waiter.addr >= start
                            && waiter.addr < end
                    })
                    .map(|index| waiters.remove(index).thread)
            };
            let Some(thread) = waiter else {
                break;
            };
            if super::wake(thread, None, Errno::EFAULT.to_ret()) {
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Number of waiters (diagnostics).
    #[allow(dead_code)] // diagnostics
    pub fn len(&self) -> usize {
        self.waiters.lock().len()
    }
}

/// Requeue waiters when source and destination share one queue lock.
fn requeue_in_place(
    queue: &WaitQueue,
    waiters: &mut Vec<Waiter>,
    source: (u64, u64),
    destination: (u64, u64),
    wake: usize,
    max: usize,
    woken: &mut Vec<Arc<Thread>>,
) -> usize {
    let mut woken_count = 0usize;
    let mut requeued = 0usize;
    let mut index = 0usize;
    while index < waiters.len() {
        let Some(waiter) = waiters.get(index) else {
            break;
        };
        if waiter.space != source.0 || waiter.addr != source.1 {
            index = index.saturating_add(1);
            continue;
        }
        if woken_count < wake {
            woken.push(waiters.remove(index).thread);
            woken_count = woken_count.saturating_add(1);
            continue;
        }
        if requeued < max {
            let Some(waiter) = waiters.get_mut(index) else {
                break;
            };
            waiter.space = destination.0;
            waiter.addr = destination.1;
            if let Some(link) = &waiter.link {
                link.publish(queue, destination.0, destination.1);
            }
            requeued = requeued.saturating_add(1);
            index = index.saturating_add(1);
            continue;
        }
        break;
    }
    requeued
}

/// Requeue waiters from one queue into another.
#[allow(clippy::too_many_arguments)]
fn requeue_move(
    destination_queue: &WaitQueue,
    source_waiters: &mut Vec<Waiter>,
    destination_waiters: &mut Vec<Waiter>,
    source: (u64, u64),
    destination: (u64, u64),
    wake: usize,
    max: usize,
    woken: &mut Vec<Arc<Thread>>,
) -> usize {
    let mut woken_count = 0usize;
    let mut requeued = 0usize;
    let mut index = 0usize;
    while index < source_waiters.len() {
        let Some(waiter) = source_waiters.get(index) else {
            break;
        };
        if waiter.space != source.0 || waiter.addr != source.1 {
            index = index.saturating_add(1);
            continue;
        }
        if woken_count < wake {
            woken.push(source_waiters.remove(index).thread);
            woken_count = woken_count.saturating_add(1);
            continue;
        }
        if requeued < max {
            let mut waiter = source_waiters.remove(index);
            waiter.space = destination.0;
            waiter.addr = destination.1;
            if let Some(link) = &waiter.link {
                link.publish(destination_queue, destination.0, destination.1);
            }
            destination_waiters.push(waiter);
            requeued = requeued.saturating_add(1);
            continue;
        }
        break;
    }
    requeued
}

impl Drop for WaitQueue {
    fn drop(&mut self) {
        let _guard = QUEUE_LOCK.lock();
        if !self.listed.swap(false, Ordering::AcqRel) {
            return;
        }
        let target = self as *const WaitQueue as *mut WaitQueue;
        let mut previous: *mut WaitQueue = ptr::null_mut();
        let mut current = QUEUE_HEAD.load(Ordering::Acquire);
        while !current.is_null() {
            // SAFETY: every listed queue is live under the registry lock.
            let next = unsafe { (*current).next.load(Ordering::Acquire) };
            if current == target {
                if previous.is_null() {
                    QUEUE_HEAD.store(next, Ordering::Release);
                } else {
                    // SAFETY: `previous` is a live listed queue.
                    unsafe { (*previous).next.store(next, Ordering::Release) };
                }
                break;
            }
            previous = current;
            current = next;
        }
    }
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}
