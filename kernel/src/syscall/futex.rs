// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Private and shared futexes.
//!
//! Private waits (flag [`futex::PRIVATE`]) use `(pid, user virtual address)`. Shared waits resolve
//! the VMA and, for a shared memory-object mapping, use `(object id, byte offset)` so two mappings
//! of the same object at different VAs share a queue; anonymous/private VMAs keep the private key.
//! There are 256 hash buckets, each a [`WaitQueue`]. `WAIT` checks the user word and enqueues the
//! caller under the bucket lock, so a concurrent `WAKE` either observes the waiter or the user
//! changed the word first (and the waiter returns `-EAGAIN`). The timeout is registered in the
//! sorted sleep list and cancelled by token when the wait finishes.
//!
//! A live wait is published through the per-thread record table [`FUTEX_RECORDS`]. That record
//! carries the exact current queue membership through [`WaitLink`], so a normal wake, timeout,
//! kick and thread exit unlink the waiter from one queue instead of walking all 256 buckets, and
//! process/range teardown selects exactly the waiters it owns. FreeBSD
//! `sys/kern/kern_umtx.c::umtxq_insert_queue`/`::umtxq_remove_queue` (BSD-2-Clause) keeps the same
//! `uq_cur_queue` membership; DragonFly `sys/kern/kern_synch.c::_tsleep_remove` (three-condition
//! BSD) removes its sleep-queue entry directly.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use alloc::sync::Arc;

use raven_abi::errno::Errno;
use raven_abi::types::futex;
use raven_sched_core::MAX_THREADS;
use raven_usercopy::UserSlice;

use crate::process;
use crate::sched;
use crate::sched::thread::Thread;
use crate::sched::wait::{WaitLink, WaitQueue};
use crate::sync::IrqSpinLock;
use crate::syscall::SyscallFrame;
use crate::time;
use crate::usercopy::copy_from_user;

/// Number of futex hash buckets.
const BUCKETS: usize = 256;
/// High bit tagging shared `(object id, offset)` keys apart from private `(pid, vaddr)` keys.
const SHARED_KEY_TAG: u64 = 1 << 63;

static QUEUES: [WaitQueue; BUCKETS] = [const { WaitQueue::new() }; BUCKETS];
static FALLBACK: WaitQueue = WaitQueue::new();

/// One live futex wait and its exact current queue membership.
struct FutexWait {
    /// The blocked thread, kept alive while the record is registered.
    thread: Arc<Thread>,
    /// Identity used by completion, exit and teardown.
    thread_id: u64,
    /// Current queue/key backpointer.
    link: Arc<WaitLink>,
    /// Set by process/range teardown so a later `WAIT` completion knows it was cancelled.
    canceled: AtomicBool,
    /// True while this record is the thread's published live wait.
    registered: AtomicBool,
}

/// Reusable per-thread wait records, open-addressed by thread id.
///
/// FreeBSD `sys/kern/kern_umtx.c::umtx_thread_init` allocates one `umtx_q` per thread and
/// `::umtx_thread_alloc` reuses it for every wait; `::umtxq_remove_queue` and
/// `::umtxq_insert_queue` move that same record between chains. Raven keeps the record and
/// its exact-membership link for the thread lifetime, so only the first blocking wait pays
/// the two `Arc` allocations. A collision probes the next slot instead of allocating a
/// second, uncached record; the table has `MAX_THREADS` slots, so every live thread always
/// finds a home. The same table is the live-wait registry: completion and teardown reach a
/// record by its thread id without searching a global vector.
static FUTEX_RECORDS: [IrqSpinLock<WaitSlot>; MAX_THREADS] =
    [const { IrqSpinLock::new(WaitSlot::Empty) }; MAX_THREADS];

const _: () = assert!(MAX_THREADS.is_power_of_two());

/// `s905-trace` boot flag cache: 2 unknown, 1 enabled, 0 disabled.
static TRACE_STATE: AtomicU8 = AtomicU8::new(2);
/// WAKE calls counted for the `s905-trace` summary.
static WAKE_CALLS: AtomicUsize = AtomicUsize::new(0);
/// Queue entries inspected by those WAKE calls.
static WAKE_INSPECTIONS: AtomicUsize = AtomicUsize::new(0);
/// Largest bucket occupancy seen at a WAKE.
static WAKE_MAX_OCCUPANCY: AtomicUsize = AtomicUsize::new(0);
/// Bitmap of the buckets that served a WAKE.
static WAKE_BUCKETS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `s905-trace` boot flag, parsed once from the kernel command line.
fn trace() -> bool {
    match TRACE_STATE.load(Ordering::Acquire) {
        0 => false,
        1 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| {
                    token == "s905-trace"
                        || token
                            .strip_prefix("s905-trace")
                            .is_some_and(|rest| rest.starts_with('='))
                });
            TRACE_STATE.store(u8::from(enabled), Ordering::Release);
            enabled
        }
    }
}

/// Record one traced WAKE for the teardown summary.
fn note_wake(bucket: usize, occupancy: usize, inspected: usize) {
    WAKE_CALLS.fetch_add(1, Ordering::Relaxed);
    WAKE_INSPECTIONS.fetch_add(inspected, Ordering::Relaxed);
    WAKE_MAX_OCCUPANCY.fetch_max(occupancy, Ordering::Relaxed);
    if let Some(word) = WAKE_BUCKETS.get(bucket.wrapping_shr(6)) {
        word.fetch_or(
            1u64.wrapping_shl(bucket.wrapping_rem(64) as u32),
            Ordering::Relaxed,
        );
    }
}

/// Print the `s905-trace` bucket/inspection summary at process teardown.
fn print_stats() {
    if !trace() {
        return;
    }
    let mut buckets = 0usize;
    for word in &WAKE_BUCKETS {
        buckets = buckets.saturating_add(word.load(Ordering::Relaxed).count_ones() as usize);
    }
    crate::kprintln!(
        "s905: stats wakes={} buckets={} max_occupancy={} inspections={}",
        WAKE_CALLS.load(Ordering::Relaxed),
        buckets,
        WAKE_MAX_OCCUPANCY.load(Ordering::Relaxed),
        WAKE_INSPECTIONS.load(Ordering::Relaxed)
    );
}

/// `futex(addr, op, val, arg4, addr2, val3)`.
pub fn dispatch(frame: &SyscallFrame) -> Result<usize, Errno> {
    let addr = frame.rdi;
    let op = frame.rsi as u32;
    let val = frame.rdx as u32;
    let timeout_ns = frame.r10;
    let process = process::current().ok_or(Errno::ESRCH)?;

    if addr & 3 != 0 {
        return Err(Errno::EINVAL);
    }
    let private = op & futex::PRIVATE != 0;
    let command = op & !futex::PRIVATE;
    let slice = UserSlice::new(addr, 4)?;
    let (space, key) = futex_key(&process, addr, private)?;
    match command {
        futex::WAIT => wait(slice, space, key, val, timeout_ns),
        futex::WAKE => {
            let max = val.min(i32::MAX as u32) as usize;
            let queue = bucket(space, key);
            let count = if trace() {
                let (count, inspected, occupancy) = queue.wake_counted(space, key, max);
                note_wake(bucket_index(space, key), occupancy, inspected);
                count
            } else {
                queue.wake(space, key, max)
            };
            Ok(count)
        }
        futex::REQUEUE => requeue(frame, &process, private, space, key, val),
        _ => Err(Errno::EINVAL),
    }
}

/// `FUTEX_REQUEUE`: wake `val` waiters at the source, move up to `arg4` of the rest to `addr2`.
fn requeue(
    frame: &SyscallFrame,
    process: &Arc<process::Process>,
    private: bool,
    source_space: u64,
    source_key: u64,
    val: u32,
) -> Result<usize, Errno> {
    let destination = frame.r8;
    if destination & 3 != 0 {
        return Err(Errno::EINVAL);
    }
    // NetBSD `futex_func_requeue` rejects negative wake and requeue counts.
    let wake = val as i32;
    let max = (frame.r10 as u32) as i32;
    if wake < 0 || max < 0 {
        return Err(Errno::EINVAL);
    }
    let _destination_slice = UserSlice::new(destination, 4)?;
    let (destination_space, destination_key) = futex_key(process, destination, private)?;
    Ok(bucket(source_space, source_key).requeue(
        (source_space, source_key),
        bucket(destination_space, destination_key),
        (destination_space, destination_key),
        wake as usize,
        max as usize,
    ))
}

/// Resolve the wait-queue key for `address`.
fn futex_key(
    process: &Arc<process::Process>,
    address: u64,
    private: bool,
) -> Result<(u64, u64), Errno> {
    if private {
        return Ok((process.id, address));
    }
    let space = process.address_space.lock();
    let space = space.as_ref().ok_or(Errno::EINVAL)?;
    match space.shared_futex_key(address)? {
        Some((object, offset)) => Ok(shared_futex_key(object, offset)),
        None => Ok((process.id, address)),
    }
}

/// Shared `(object id, byte offset)` wait-queue key.
pub(crate) fn shared_futex_key(object: u64, offset: u64) -> (u64, u64) {
    (SHARED_KEY_TAG | object, offset)
}

/// Selftest support: wait on `address` using the current process mapping identity.
#[allow(dead_code)]
pub(crate) fn selftest_wait_address(
    address: u64,
    expected: u32,
    timeout_ns: u64,
) -> Result<usize, Errno> {
    let process = process::current().ok_or(Errno::ESRCH)?;
    let slice = UserSlice::new(address, 4)?;
    let (space, key) = futex_key(&process, address, false)?;
    wait(slice, space, key, expected, timeout_ns)
}

fn wait(
    slice: UserSlice,
    space: u64,
    key: u64,
    expected: u32,
    timeout_ns: u64,
) -> Result<usize, Errno> {
    // FreeBSD `kern_umtx.c::do_wait` compares the user word before the queue lock, so a
    // mismatch returns `EAGAIN` without building a wait record; the queue-locked check below
    // still closes the waker race.
    let mut bytes = [0u8; 4];
    copy_from_user(&mut bytes, slice)?;
    if u32::from_le_bytes(bytes) != expected {
        return Err(Errno::EAGAIN);
    }

    let thread = sched::current_thread().ok_or(Errno::ESRCH)?;
    let thread_id = thread.id;
    let token = sched::begin_block_interruptible()?;
    if sched::take_kick() {
        sched::end_block(token);
        return Err(Errno::EINTR);
    }
    if timeout_ns != 0 {
        let deadline = time::now_ns().saturating_add(timeout_ns);
        sched::add_sleep(token, deadline, Errno::ETIMEDOUT.to_ret());
    }

    // Register before enqueue: a process/range teardown that runs between the two sees the wait
    // and cancels it, and the completion below removes the just-enqueued entry. The record is
    // thread-owned and reused, so re-arm its link for this key before publishing it.
    let record = take_thread_record(&thread);
    record.link.reset(space, key);
    record.canceled.store(false, Ordering::Release);
    register(Arc::clone(&record));

    let link = Arc::clone(&record.link);
    let queue = bucket(space, key);
    let queued = queue.enqueue_if_linked(space, key, &link, || {
        let mut bytes = [0u8; 4];
        copy_from_user(&mut bytes, slice)?;
        Ok(u32::from_le_bytes(bytes) == expected)
    });
    // No `Arc` may stay on this stack across `block_current`: a terminal-process filter can reap
    // the thread without resuming it and never run these destructors.
    drop(link);
    drop(record);
    drop(thread);
    match queued {
        Ok(true) => {}
        Ok(false) => {
            unregister(thread_id);
            sched::end_block(token);
            return Err(Errno::EAGAIN);
        }
        Err(error) => {
            unregister(thread_id);
            sched::end_block(token);
            return Err(error);
        }
    }

    let status = sched::block_current();
    let kicked = sched::take_kick();
    complete_wait(thread_id);
    sched::end_block(token);
    if status == Errno::EINTR.to_ret() || kicked {
        Err(Errno::EINTR)
    } else if status == Errno::EFAULT.to_ret() {
        Err(Errno::EFAULT)
    } else if status == 0 {
        Ok(0)
    } else {
        Err(Errno::ETIMEDOUT)
    }
}

/// One record-table slot.
enum WaitSlot {
    /// Never used; terminates a probe chain.
    Empty,
    /// A released record; skipped by lookups and reused by later inserts.
    Released,
    /// A live thread's reusable record.
    Live(Arc<FutexWait>),
}

/// Publish a live wait for completion, exit and teardown.
fn register(wait: Arc<FutexWait>) {
    wait.registered.store(true, Ordering::Release);
}

/// Direct-map start of a thread's probe chain.
fn record_slot(thread_id: u64) -> usize {
    (thread_id as usize) & (MAX_THREADS - 1)
}

/// Find the live record of `thread_id`, following the open-addressed probe chain.
fn find_record(thread_id: u64) -> Option<Arc<FutexWait>> {
    let start = record_slot(thread_id);
    for step in 0..MAX_THREADS {
        let index = start.wrapping_add(step) & (MAX_THREADS - 1);
        let slot_lock = FUTEX_RECORDS.get(index)?;
        let slot = slot_lock.lock();
        match &*slot {
            WaitSlot::Empty => return None,
            WaitSlot::Released => {}
            WaitSlot::Live(record) => {
                if record.thread_id == thread_id {
                    return Some(Arc::clone(record));
                }
            }
        }
    }
    None
}

/// Fetch the thread's wait record, creating it on the first blocking wait.
///
/// A slot collision probes the next slot; it never allocates a second record for the same
/// thread. A released slot is reused, so the table never grows past `MAX_THREADS` entries.
fn take_thread_record(thread: &Arc<Thread>) -> Arc<FutexWait> {
    let start = record_slot(thread.id);
    let mut reuse = None;
    for step in 0..MAX_THREADS {
        let index = start.wrapping_add(step) & (MAX_THREADS - 1);
        let Some(slot_lock) = FUTEX_RECORDS.get(index) else {
            break;
        };
        let slot = slot_lock.lock();
        match &*slot {
            WaitSlot::Live(record) if record.thread_id == thread.id => {
                return Arc::clone(record);
            }
            WaitSlot::Released if reuse.is_none() => reuse = Some(index),
            WaitSlot::Empty if reuse.is_none() => {
                reuse = Some(index);
                break;
            }
            WaitSlot::Empty => break,
            _ => {}
        }
    }
    let Some(index) = reuse else {
        // Every slot belongs to another live thread: unreachable while the scheduler caps
        // live threads at MAX_THREADS, but keep the wait correct rather than sharing a record.
        return new_thread_record(thread);
    };
    // Allocate outside the slot lock, then install if the slot is still free.
    loop {
        let record = new_thread_record(thread);
        let Some(slot_lock) = FUTEX_RECORDS.get(index) else {
            return record;
        };
        let mut slot = slot_lock.lock();
        if matches!(*slot, WaitSlot::Empty | WaitSlot::Released) {
            *slot = WaitSlot::Live(Arc::clone(&record));
            return record;
        }
        if let WaitSlot::Live(existing) = &*slot
            && existing.thread_id == thread.id
        {
            return Arc::clone(existing);
        }
        drop(slot);
        // Another thread won the slot; re-probe instead of stacking an uncached record.
        if let Some(found) = find_record(thread.id) {
            return found;
        }
    }
}

/// One wait record for `thread`.
fn new_thread_record(thread: &Arc<Thread>) -> Arc<FutexWait> {
    Arc::new(FutexWait {
        thread: Arc::clone(thread),
        thread_id: thread.id,
        link: Arc::new(WaitLink::new(0, 0)),
        canceled: AtomicBool::new(false),
        registered: AtomicBool::new(false),
    })
}

/// Drop the reusable record of a thread that is exiting.
fn release_thread_record(thread_id: u64) {
    let start = record_slot(thread_id);
    for step in 0..MAX_THREADS {
        let index = start.wrapping_add(step) & (MAX_THREADS - 1);
        let Some(slot_lock) = FUTEX_RECORDS.get(index) else {
            return;
        };
        let mut slot = slot_lock.lock();
        match &*slot {
            WaitSlot::Empty => return,
            WaitSlot::Live(record) if record.thread_id == thread_id => {
                *slot = WaitSlot::Released;
                return;
            }
            _ => {}
        }
    }
}

/// Take the published wait of `thread_id`, if it is still registered.
fn take_thread(thread_id: u64) -> Option<Arc<FutexWait>> {
    let wait = find_record(thread_id)?;
    wait.registered.load(Ordering::Acquire).then_some(wait)
}

/// Unlink the waiter's exact current queue entry and drop its record.
///
/// `complete` is false for the `-EAGAIN` path, where nothing was enqueued.
fn unlink_record(thread_id: u64, complete: bool) -> Option<(usize, bool)> {
    let wait = take_thread(thread_id)?;
    wait.registered.store(false, Ordering::Release);
    let (queues, found) = wait.link.unlink();
    if complete && crate::process::s194_trace() {
        crate::kprintln!(
            "s894: complete tid={thread_id} queues={queues} found={}",
            u8::from(found)
        );
    }
    Some((queues, found))
}

/// Regular completion after `block_current` returns.
fn complete_wait(thread_id: u64) {
    let _ = unlink_record(thread_id, true);
}

/// `-EAGAIN`/error path before blocking: no trace, no queue entry.
fn unregister(thread_id: u64) {
    let _ = unlink_record(thread_id, false);
}

/// Wake up to `max` waiters on `address` in `process` (robust-list walk).
#[allow(dead_code)]
pub fn wake_process_address(process: &Arc<process::Process>, address: u64, max: usize) -> usize {
    let Ok((space, key)) = futex_key(process, address, false) else {
        return 0;
    };
    wake_resolved(space, key, max)
}

/// Wake waiters for an already-resolved shared/private queue key.
pub(crate) fn wake_resolved(space: u64, key: u64, max: usize) -> usize {
    bucket(space, key).wake(space, key, max)
}

/// Drop every futex waiter owned by `thread_id` (thread exit and terminal reaping).
pub fn remove_thread(thread_id: u64) {
    if let Some(wait) = take_thread(thread_id) {
        wait.registered.store(false, Ordering::Release);
        let (queues, found) = wait.link.unlink();
        if crate::process::s194_trace() {
            crate::kprintln!(
                "s894: exit tid={thread_id} queues={queues} found={}",
                u8::from(found)
            );
        }
    }
    release_thread_record(thread_id);
}

/// Non-blocking holder check for the metrics-thread census.
pub fn try_contains_thread(thread_id: u64) -> Option<bool> {
    Some(find_record(thread_id).is_some_and(|wait| wait.registered.load(Ordering::Acquire)))
}

/// Wake and cancel every futex waiter owned by `process_id` (process teardown).
pub fn remove_process(process_id: u64) {
    let (records, queues, woken) = cancel_matching(
        |wait| wait.thread.process.id == process_id,
        Errno::EIO.to_ret(),
    );
    report("process", process_id, records, queues, woken);
    print_stats();
}

/// Live futex waiters across all buckets (S36 timeout-retention diagnostic).
pub fn waiters_len() -> usize {
    let mut count = 0usize;
    for slot_lock in &FUTEX_RECORDS {
        let slot = slot_lock.lock();
        if let WaitSlot::Live(wait) = &*slot
            && wait.registered.load(Ordering::Acquire)
        {
            count = count.saturating_add(1);
        }
    }
    count
}

/// Wake private-key waiters in `[start, end)` after an unmap.
pub fn remove_private_range(process_id: u64, start: u64, end: u64) {
    let (records, queues, woken) = cancel_matching(
        |wait| {
            wait.thread.process.id == process_id
                && wait.link.space() == process_id
                && wait.link.addr() >= start
                && wait.link.addr() < end
        },
        Errno::EFAULT.to_ret(),
    );
    report("private", process_id, records, queues, woken);
}

/// Wake shared-key waiters of `object_id` in `[start, end)` after an unmap.
pub fn remove_shared_range(process_id: u64, object_id: u64, start: u64, end: u64) {
    let object_space = SHARED_KEY_TAG | object_id;
    let (records, queues, woken) = cancel_matching(
        |wait| {
            wait.thread.process.id == process_id
                && wait.link.space() == object_space
                && wait.link.addr() >= start
                && wait.link.addr() < end
        },
        Errno::EFAULT.to_ret(),
    );
    report("shared", process_id, records, queues, woken);
}

/// Cancel every registered wait matching `predicate` once.
///
/// The record stays registered until its own completion (or the terminal reaper) removes it, so a
/// teardown that runs between registration and enqueue cannot leave the later entry behind: the
/// waiter sees `canceled` through its own completion and unlinks the entry it just pushed.
fn cancel_matching(predicate: impl Fn(&FutexWait) -> bool, status: isize) -> (usize, usize, usize) {
    let mut records = 0usize;
    let mut queues = 0usize;
    let mut woken = 0usize;
    loop {
        let wait = {
            let mut found = None;
            for slot_lock in &FUTEX_RECORDS {
                let slot = slot_lock.lock();
                let WaitSlot::Live(wait) = &*slot else {
                    continue;
                };
                if wait.registered.load(Ordering::Acquire)
                    && !wait.canceled.load(Ordering::Acquire)
                    && predicate(wait)
                {
                    wait.canceled.store(true, Ordering::Release);
                    found = Some(Arc::clone(wait));
                    break;
                }
            }
            let Some(wait) = found else {
                break;
            };
            wait
        };
        records = records.saturating_add(1);
        let (locks, _) = wait.link.unlink();
        if locks != 0 {
            queues = queues.saturating_add(1);
        }
        if sched::wake(Arc::clone(&wait.thread), None, status) {
            woken = woken.saturating_add(1);
        }
    }
    (records, queues, woken)
}

/// Print the teardown membership counters selected by `s194-trace`.
fn report(kind: &str, process_id: u64, records: usize, queues: usize, woken: usize) {
    if crate::process::s194_trace() {
        crate::kprintln!(
            "s894: teardown kind={kind} pid={process_id} waiters={records} queues={queues} woken={woken}"
        );
    }
}

/// Wake every futex waiter on `(space, addr)`.
///
/// Used by `THREAD_EXIT`/`THREAD_EXIT_EX` after the clear-on-exit word is
/// stored; the address key matches the private-futex bucket used by `WAIT`.
pub fn wake_address(space: u64, addr: u64) {
    let _ = bucket(space, addr).wake(space, addr, usize::MAX);
}

/// Hash bucket for a futex key.
///
/// FreeBSD `sys/kern/kern_umtx.c::umtxq_hash` adds the two key components and multiplies the
/// sum by the golden ratio, then takes the top bits as the chain number. Raven uses the same
/// Fibonacci mix over `space + address`: the address and the space identity both move the
/// result, so private futexes of one process and shared object offsets do not collapse into
/// one bucket.
pub(crate) fn bucket_index(space: u64, addr: u64) -> usize {
    let mixed = space.wrapping_add(addr).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    mixed.wrapping_shr(56) as usize
}

fn bucket(space: u64, addr: u64) -> &'static WaitQueue {
    QUEUES.get(bucket_index(space, addr)).unwrap_or(&FALLBACK)
}

const _: () = assert!(BUCKETS == 256);

#[cfg(test)]
#[path = "futex_ut.rs"]
mod tests;
