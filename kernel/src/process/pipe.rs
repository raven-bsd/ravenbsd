// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel pipe endpoints and the 64 KiB ring behind them.
//!
//! A pipe is one shared ring plus two endpoint handles. Every `Object::Pipe` clone is one live
//! handle: `PROC_FORK`, `HANDLE_DUP` and `HANDLE_TRANSFER` just clone the `Arc`, so the reader and
//! writer counts follow the handle table rather than a second descriptor table. Dropping the last
//! write end wakes readers with EOF; dropping the last read end wakes writers with EPIPE.
//!
//! Lock order: the pipe state mutex is a leaf. Read/write paths release it before waking a wait
//! queue, and `WaitQueue::enqueue_if` takes it under the wait-queue lock, so the two locks never
//! nest in opposite orders. User copies happen with the state lock held but never sleep.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_usercopy::UserSlice;
use spin::Mutex;

use crate::event::evq_core::{HUP, READABLE, WRITABLE};
use crate::process;
use crate::sched;
use crate::sched::wait::WaitQueue;
use crate::usercopy::{copy_from_user_present, copy_to_user_present};

// The ring's wrap arithmetic is bounded by the fixed capacity and cannot overflow.
#[allow(clippy::arithmetic_side_effects)]
#[path = "../../../crates/raven-ipc/src/pipe_ring.rs"]
pub(crate) mod ring;

/// Pipe ring capacity in bytes.
#[allow(dead_code)] // part of the primitive's documented contract; F_GETPIPE_SZ arrives later
pub const PIPE_CAPACITY: usize = ring::PIPE_CAPACITY;
/// `O_NONBLOCK` (Linux/libc value; the native ABI reuses the descriptor flags).
pub const O_NONBLOCK: u32 = 0o4000;
/// `O_CLOEXEC` (Linux/libc value; no exec exists yet, so it is recorded for the exec ticket).
pub const O_CLOEXEC: u32 = 0o2000000;

/// POSIX `SIGPIPE`.
const SIGPIPE: u32 = 13;
/// Wait-queue key for readers of one pipe.
const WAIT_READ: u64 = 1;
/// Wait-queue key for writers of one pipe.
const WAIT_WRITE: u64 = 2;

/// POSIX `PIPE_BUF`: writes of at most this many bytes are atomic.
///
/// Mirrors the user-visible `PIPE_BUF` in `libc/ravenlibc/include/limits.h` and the
/// `libc-ravenbsd` constant; the ring is larger than this value, so an atomic write always fits.
const PIPE_BUF: usize = 4096;

/// Next pipe id (the wait-queue key space).
static NEXT_PIPE_ID: AtomicU64 = AtomicU64::new(1);

/// S912 evidence switch: 0 unknown, 1 enabled, 2 disabled.
static PIPE_METRICS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// True when the S912 pipe evidence print is enabled (`s912-pipecheck` on the command line).
///
/// The first call parses the boot command line once; later calls are one relaxed load.  With the
/// key absent, the hot paths do no timing and no counter work.
fn pipe_metrics() -> bool {
    match PIPE_METRICS.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s912-pipecheck" || token.starts_with("s912-pipecheck="));
            PIPE_METRICS.store(if enabled { 1 } else { 2 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Evidence counters for one pipe, sampled while `s912-pipecheck` is on the command line.
///
/// `reads`/`writes` count transferred chunks, `data_wakes` counts reader waiters woken by data
/// or by a read that leaves data behind, `space_wakes` counts writer waiters woken by a read,
/// and `eof_wakes`/`epipe_wakes` count the terminal wakeups.  Hold time covers the ring state
/// lock from the transfer decision to the release; it does not include a wait.
struct PipeMetrics {
    reads: AtomicU64,
    writes: AtomicU64,
    data_wakes: AtomicU64,
    space_wakes: AtomicU64,
    eof_wakes: AtomicU64,
    epipe_wakes: AtomicU64,
    hold_total_ns: AtomicU64,
    hold_max_ns: AtomicU64,
}

impl PipeMetrics {
    const fn new() -> Self {
        Self {
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            data_wakes: AtomicU64::new(0),
            space_wakes: AtomicU64::new(0),
            eof_wakes: AtomicU64::new(0),
            epipe_wakes: AtomicU64::new(0),
            hold_total_ns: AtomicU64::new(0),
            hold_max_ns: AtomicU64::new(0),
        }
    }
}

/// Start a hold-time sample, or `None` when the evidence switch is off.
fn metrics_now() -> Option<u64> {
    pipe_metrics().then(crate::time::now_ns)
}

/// One end of a pipe.
///
/// Cloning `Object::Pipe` clones this `Arc`; the last handle clone drops the endpoint, which
/// decrements the reader or writer count exactly once. `nonblock` and `cloexec` are captured at
/// `pipe2` time because the descriptor is immutable until `fcntl`/`exec` land.
pub struct PipeEnd {
    pipe: Arc<Pipe>,
    writer: bool,
    nonblock: bool,
    cloexec: bool,
}

impl PipeEnd {
    /// Watcher key shared by both ends of this pipe.
    pub(crate) fn event_key(&self) -> u64 {
        crate::event::pipe_key(self.pipe.id)
    }

    /// True for the read end.
    pub const fn is_reader(&self) -> bool {
        !self.writer
    }

    /// True when the end was created with `O_NONBLOCK`.
    #[allow(dead_code)] // F_GETFL will report it when fcntl lands
    pub const fn is_nonblock(&self) -> bool {
        self.nonblock
    }

    /// True when the end records `O_CLOEXEC`.
    #[allow(dead_code)] // consumed by the future exec close-on-exec sweep
    pub const fn is_cloexec(&self) -> bool {
        self.cloexec
    }

    /// Current EVQ readiness bits for this pipe end.
    ///
    /// Read end: data is `READABLE`; a closed writer is `READABLE|HUP` (a read returns EOF);
    /// otherwise it is not ready. Write end: no reader is `HUP`; any free ring space is
    /// `WRITABLE`; a full ring is not ready.
    pub fn readiness(&self) -> u32 {
        let state = self.pipe.state.lock();
        if self.writer {
            if state.read_ends == 0 {
                return HUP;
            }
            return if state.ring.free() != 0 { WRITABLE } else { 0 };
        }
        let mut events = 0;
        if !state.ring.is_empty() {
            events |= READABLE;
        }
        if state.write_ends == 0 {
            events |= READABLE | HUP;
        }
        events
    }

    /// Wake and remove every pipe waiter owned by `process_id`.
    ///
    /// A thread blocked in `read`/`write` holds this endpoint's `Arc` and a wait-queue entry;
    /// process teardown must wake it with `EIO`, otherwise the entry, the thread and its kernel
    /// stack survive the process.  The other end of the pipe is untouched.
    pub fn wake_process(&self, process_id: u64) {
        let _ = self.pipe.readers.wake_process(process_id);
        let _ = self.pipe.writers.wake_process(process_id);
    }

    /// True when both handles refer to the same pipe ring.
    pub fn same_pipe(&self, other: &PipeEnd) -> bool {
        Arc::ptr_eq(&self.pipe, &other.pipe)
    }

    /// Release the 64 KiB ring when no live process holds either end.
    ///
    /// A blocked reader/writer leaves an endpoint `Arc` on an abandoned kernel stack.  The
    /// endpoint structure itself is small, but the ring must not stay allocated after the last
    /// live process reference is gone.
    pub fn retire(&self) {
        let mut state = self.pipe.state.lock();
        state.read_ends = 0;
        state.write_ends = 0;
        if let Some(empty) = ring::Ring::new(1) {
            state.ring = empty;
        }
        drop(state);
        crate::event::notify_source(self.event_key());
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let (wake_writers, wake_readers) = {
            let mut state = self.pipe.state.lock();
            if self.writer {
                state.write_ends = state.write_ends.saturating_sub(1);
            } else {
                state.read_ends = state.read_ends.saturating_sub(1);
            }
            (state.read_ends == 0, state.write_ends == 0)
        };
        if wake_writers {
            let woken = self.pipe.writers.wake_all();
            self.pipe.count_wakes(&self.pipe.metrics.epipe_wakes, woken);
        }
        if wake_readers {
            let woken = self.pipe.readers.wake_all();
            self.pipe.count_wakes(&self.pipe.metrics.eof_wakes, woken);
        }
        crate::event::notify_source(self.event_key());
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if !pipe_metrics() {
            return;
        }
        let metrics = &self.metrics;
        crate::kprintln!(
            "s912: pipe id={} reads={} writes={} data_wakes={} space_wakes={} eof_wakes={} \
             epipe_wakes={} hold_total_ns={} hold_max_ns={}",
            self.id,
            metrics.reads.load(Ordering::Relaxed),
            metrics.writes.load(Ordering::Relaxed),
            metrics.data_wakes.load(Ordering::Relaxed),
            metrics.space_wakes.load(Ordering::Relaxed),
            metrics.eof_wakes.load(Ordering::Relaxed),
            metrics.epipe_wakes.load(Ordering::Relaxed),
            metrics.hold_total_ns.load(Ordering::Relaxed),
            metrics.hold_max_ns.load(Ordering::Relaxed),
        );
    }
}

/// The shared pipe state.
struct Pipe {
    id: u64,
    state: Mutex<PipeState>,
    readers: WaitQueue,
    writers: WaitQueue,
    metrics: PipeMetrics,
}

impl Pipe {
    /// Record how long the ring state lock was held for one transfer.
    fn record_hold(&self, start: Option<u64>) {
        let Some(start) = start else {
            return;
        };
        let held = crate::time::now_ns().saturating_sub(start);
        self.metrics
            .hold_total_ns
            .fetch_add(held, Ordering::Relaxed);
        self.metrics.hold_max_ns.fetch_max(held, Ordering::Relaxed);
    }

    /// Add woken waiters to one evidence counter.
    fn count_wakes(&self, counter: &AtomicU64, woken: usize) {
        if pipe_metrics() {
            counter.fetch_add(u64::try_from(woken).unwrap_or(u64::MAX), Ordering::Relaxed);
        }
    }
}

struct PipeState {
    ring: ring::Ring,
    read_ends: u32,
    write_ends: u32,
}

/// Create one pipe and its two endpoints.
///
/// `flags` accepts only [`O_CLOEXEC`] and [`O_NONBLOCK`]. `O_NONBLOCK` applies to both ends, as
/// on Linux; `O_CLOEXEC` is recorded per endpoint for a future exec.
pub fn create(flags: u32) -> Result<(Arc<PipeEnd>, Arc<PipeEnd>), Errno> {
    if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
        return Err(Errno::EINVAL);
    }
    let ring = ring::Ring::pipe().ok_or(Errno::ENOMEM)?;
    let id = NEXT_PIPE_ID.fetch_add(1, Ordering::Relaxed);
    let pipe = Arc::new(Pipe {
        id,
        state: Mutex::new(PipeState {
            ring,
            read_ends: 1,
            write_ends: 1,
        }),
        readers: WaitQueue::new(),
        writers: WaitQueue::new(),
        metrics: PipeMetrics::new(),
    });
    let nonblock = flags & O_NONBLOCK != 0;
    let cloexec = flags & O_CLOEXEC != 0;
    let reader = Arc::new(PipeEnd {
        pipe: Arc::clone(&pipe),
        writer: false,
        nonblock,
        cloexec,
    });
    let writer = Arc::new(PipeEnd {
        pipe,
        writer: true,
        nonblock,
        cloexec,
    });
    Ok((reader, writer))
}

/// Read one chunk from the read end.
///
/// Returns at most `destination.length()` bytes and never blocks when data is already buffered.
/// An empty ring with live writers blocks (or `EAGAIN` with `O_NONBLOCK`); an empty ring with no
/// writers returns 0 (EOF).
pub fn read(end: &Arc<PipeEnd>, destination: UserSlice) -> Result<usize, Errno> {
    if end.writer {
        return Err(Errno::EBADF);
    }
    if destination.is_empty() {
        return Ok(0);
    }
    let limit = usize::try_from(destination.length()).map_err(|_| Errno::EINVAL)?;
    let mut prepared = 0;
    loop {
        let mut state = end.pipe.state.lock();
        if state.ring.is_empty() {
            if state.write_ends == 0 {
                return Ok(0);
            }
            if end.nonblock {
                return Err(Errno::EAGAIN);
            }
            drop(state);
            // `enqueue_if` runs its condition under the wait-queue lock and enqueues when it is
            // true: "still empty and a writer may arrive" is exactly the wait predicate.
            wait(&end.pipe.readers, end.pipe.id, WAIT_READ, || {
                let state = end.pipe.state.lock();
                Ok(state.ring.is_empty() && state.write_ends != 0)
            })?;
            continue;
        }
        let want = state.ring.len().min(limit);
        if want > prepared {
            drop(state);
            crate::process::prepare_user_buffer(
                UserSlice::new(destination.address(), want as u64)?,
                true,
            )?;
            prepared = want;
            continue;
        }
        let hold_start = metrics_now();
        let (first, second) = state.ring.read_parts();
        let first_take = want.min(first.len());
        if let Some(bytes) = first.get(..first_take) {
            copy_out(destination.address(), bytes)?;
        }
        let second_take = want.saturating_sub(first_take).min(second.len());
        if second_take != 0
            && let Some(bytes) = second.get(..second_take)
        {
            copy_out(
                destination.address().saturating_add(first_take as u64),
                bytes,
            )?;
        }
        let copied = first_take.saturating_add(second_take);
        state.ring.consume(copied);
        let remaining = !state.ring.is_empty();
        end.pipe.record_hold(hold_start);
        drop(state);
        // Every blocked writer can accept at least one byte after a read, so the donor's
        // all-waiter wake on the write side is kept: a PIPE_BUF writer may need more than this
        // read freed and must see every later drain.
        let woken = end.pipe.writers.wake_all();
        end.pipe.count_wakes(&end.pipe.metrics.space_wakes, woken);
        // One reader is enough to make progress. If more data is still buffered, pass the wake
        // to the next reader before returning so a small read cannot leave a reader blocked with
        // data in the ring.
        if remaining {
            let woken = end.pipe.readers.wake(end.pipe.id, WAIT_READ, 1);
            end.pipe.count_wakes(&end.pipe.metrics.data_wakes, woken);
        }
        if pipe_metrics() {
            end.pipe.metrics.reads.fetch_add(1, Ordering::Relaxed);
        }
        crate::event::notify_source(end.event_key());
        return Ok(copied);
    }
}

/// Write one buffer to the write end.
///
/// A blocking write fills the ring and waits for readers until every byte is written. A
/// non-blocking write returns the bytes that fitted (or `EAGAIN` when none did). A pipe with no
/// read end queues `SIGPIPE` on the caller and returns `EPIPE`.
pub fn write(end: &Arc<PipeEnd>, source: UserSlice) -> Result<usize, Errno> {
    if !end.writer {
        return Err(Errno::EBADF);
    }
    if source.is_empty() {
        return Ok(0);
    }
    let total = usize::try_from(source.length()).map_err(|_| Errno::EINVAL)?;
    let mut done = 0usize;
    let mut prepared = 0;
    loop {
        let mut state = end.pipe.state.lock();
        if state.read_ends == 0 {
            drop(state);
            raise_sigpipe();
            return Err(Errno::EPIPE);
        }
        // FreeBSD `pipe_write` and NetBSD `pipe_write`: a write of at most `PIPE_BUF` bytes waits
        // for the whole block, so another writer cannot interleave inside it. A larger write may
        // make partial progress with whatever space is available.
        let needed = if total <= PIPE_BUF {
            total.saturating_sub(done).max(1)
        } else {
            1
        };
        let free = state.ring.free();
        if free < needed {
            if end.nonblock {
                return if done == 0 {
                    Err(Errno::EAGAIN)
                } else {
                    Ok(done)
                };
            }
            drop(state);
            // A kick after a partial write reports the bytes already accepted rather than
            // discarding them.
            if let Err(error) = wait(&end.pipe.writers, end.pipe.id, WAIT_WRITE, || {
                let state = end.pipe.state.lock();
                Ok(state.ring.free() < needed && state.read_ends != 0)
            }) {
                return if error == Errno::EINTR && done != 0 {
                    Ok(done)
                } else {
                    Err(error)
                };
            }
            continue;
        }
        let chunk = total.saturating_sub(done).min(free);
        let chunk_end = done.checked_add(chunk).ok_or(Errno::EFAULT)?;
        if chunk_end > prepared {
            drop(state);
            let address = source
                .address()
                .checked_add(done as u64)
                .ok_or(Errno::EFAULT)?;
            let range = UserSlice::new(address, chunk as u64)?;
            if let Err(error) = crate::process::prepare_user_buffer(range, false) {
                return if error == Errno::EINTR && done != 0 {
                    Ok(done)
                } else {
                    Err(error)
                };
            }
            prepared = chunk_end;
            continue;
        }
        let hold_start = metrics_now();
        let (first, second) = state.ring.write_parts();
        let first_take = chunk.min(first.len());
        if let Some(bytes) = first.get_mut(..first_take) {
            copy_in(bytes, source.address().saturating_add(done as u64))?;
        }
        let second_take = chunk.saturating_sub(first_take).min(second.len());
        if second_take != 0
            && let Some(bytes) = second.get_mut(..second_take)
        {
            copy_in(
                bytes,
                source
                    .address()
                    .saturating_add(done.saturating_add(first_take) as u64),
            )?;
        }
        let copied = first_take.saturating_add(second_take);
        state.ring.produce(copied);
        end.pipe.record_hold(hold_start);
        drop(state);
        // One reader can consume this chunk; if its buffer is smaller than the chunk, the read
        // path passes the wake on while data remains. Waking every reader here would wake the
        // ones that immediately block again.
        let woken = end.pipe.readers.wake(end.pipe.id, WAIT_READ, 1);
        end.pipe.count_wakes(&end.pipe.metrics.data_wakes, woken);
        if pipe_metrics() {
            end.pipe.metrics.writes.fetch_add(1, Ordering::Relaxed);
        }
        crate::event::notify_source(end.event_key());
        done = done.saturating_add(copied);
        if done >= total {
            return Ok(done);
        }
        if end.nonblock {
            return Ok(done);
        }
    }
}

fn copy_out(address: u64, bytes: &[u8]) -> Result<(), Errno> {
    if bytes.is_empty() {
        return Ok(());
    }
    let length = u64::try_from(bytes.len()).map_err(|_| Errno::EINVAL)?;
    copy_to_user_present(UserSlice::new(address, length)?, bytes)
}

fn copy_in(destination: &mut [u8], address: u64) -> Result<(), Errno> {
    let length = u64::try_from(destination.len()).map_err(|_| Errno::EINVAL)?;
    copy_from_user_present(destination, UserSlice::new(address, length)?)
}

/// Queue `SIGPIPE` on the calling process. The kernel keeps dispositions in userspace, so the
/// signal is queued for `PROC_SIGRECV` rather than terminating the process here.
fn raise_sigpipe() {
    if let Some(caller) = process::current() {
        caller.queue_signal(SIGPIPE, 0);
    }
}

/// Block the current thread while `condition` is true.
///
/// Mirrors the futex/wait pattern: `enqueue_if` runs the condition under the wait-queue lock and
/// enqueues only when it is true; the caller is removed after the wake, and an exit kick
/// surfaces as `EINTR`.
fn wait(
    queue: &WaitQueue,
    space: u64,
    addr: u64,
    condition: impl FnOnce() -> Result<bool, Errno>,
) -> Result<(), Errno> {
    let thread_id = sched::current_thread()
        .map(|thread| thread.id)
        .ok_or(Errno::ESRCH)?;
    let token = sched::begin_block_interruptible()?;
    if sched::take_kick() {
        sched::end_block(token);
        return Err(Errno::EINTR);
    }
    match queue.enqueue_if(space, addr, condition) {
        Ok(true) => {}
        Ok(false) => {
            sched::end_block(token);
            return Ok(());
        }
        Err(error) => {
            sched::end_block(token);
            return Err(error);
        }
    }
    let status = sched::block_current();
    let kicked = sched::take_kick();
    queue.remove(space, addr, thread_id);
    sched::end_block(token);
    if status == Errno::EINTR.to_ret() || kicked {
        Err(Errno::EINTR)
    } else if status == Errno::EFAULT.to_ret() {
        Err(Errno::EFAULT)
    } else {
        Ok(())
    }
}
