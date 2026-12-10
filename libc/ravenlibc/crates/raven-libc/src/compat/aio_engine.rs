// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: the userspace completion model follows musl:src/aio/aio.c and
// musl:src/aio/aio_suspend.c @ 7813e9119eb5fe681b6750b8a033a0490bca0941 (MIT); the submission
// validation, the job/worker split, the fsync ordering and the `aio_cancel` result words follow
// FreeBSD sys/kern/vfs_aio.c (`aio_aqueue`, `aio_queue_file`, `aio_selectjob`,
// `aio_process_sync`, `aio_complete`) @ 133344405f532bd54ff3629a77d4c4e062f01fdb (BSD-2-Clause).
//
//! The POSIX AIO engine: one accepted file reference and one queue node per job, serviced by a
//! bounded pool of reusable worker threads.
//!
//! The kernel has no asynchronous-I/O primitive. This engine uses the existing file primitives
//! (`pread`/`pwrite` for a regular file, `read`/`write` for a stream, `fsync` for the sync
//! operations), the pthread seam for the workers, and one process-wide futex word as the
//! completion event that `aio_suspend` waits on. The caller owns the control block and the
//! buffer for the whole request, exactly as POSIX requires.
//!
//! A job is the engine's own record: it copies the request fields at submission, holds a
//! duplicated descriptor that keeps the accepted open-file description alive across a caller
//! `close`/reuse, and links itself through engine-owned queue nodes. The caller's
//! `__next`/`__prev` words are never used. Completion is published after the job is unlinked,
//! under the list lock, so `aio_error` cannot observe a finished request while the engine still
//! holds a queue link in caller storage. `aio_fsync` jobs wait for the earlier queued transfers
//! on the same open-file description, exactly as FreeBSD `aio_queue_file` does.

use alloc::boxed::Box;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicIsize, AtomicU32, AtomicUsize, Ordering};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::fcntl::{O_ACCMODE, O_DSYNC, O_RDWR, O_SYNC, O_WRONLY};
use raven_libc_abi::signal::{SIGEV_NONE, SIGEV_SIGNAL};
use raven_libc_abi::structs::{Sigevent, Timespec};
use raven_libc_ipc::aio::{
    self, AIO_ALLDONE, AIO_CANCELED, AIO_NOTCANCELED, ControlBlock, LIO_NOP, LIO_NOWAIT, LIO_READ,
    LIO_WAIT, LIO_WRITE,
};
use raven_libc_platform::{Lock, OfdKind, Platform, SysBackend};

use crate::ffi::errno;
use crate::ffi::lock::SpinLock;

/// The block is linked and no worker has started its transfer.
const STATE_QUEUED: c_int = 0;
/// The worker is performing the transfer.
const STATE_RUNNING: c_int = 1;
/// A cancel was accepted before the worker started.
const STATE_CANCEL: c_int = 2;

/// Encoded operation: read.
const OP_READ: c_int = 0;
/// Encoded operation: write.
const OP_WRITE: c_int = 1;
/// Encoded operation: `O_SYNC` flush.
const OP_SYNC: c_int = 2;
/// Encoded operation: `O_DSYNC` flush.
const OP_DSYNC: c_int = 3;
/// `op` bit: the descriptor has no file position (stream).
const STREAM_FLAG: c_int = 0x100;

/// The reusable worker bound. FreeBSD `sys/sys/aio.h` sets `TARGET_AIO_PROCS` to four; the
/// worker stacks are therefore bounded independently of the number of outstanding requests.
const MAX_WORKERS: usize = 4;

/// The kernel's monotonic clock number (see `time/alarm.rs`).
const KERNEL_CLOCK_MONOTONIC: u32 = 1;

/// A bad descriptor, in the C-library error domain.
const EBADF_ERR: Errno = Errno(raven_libc_abi::errno::EBADF as u16);
/// A bad caller pointer, in the C-library error domain.
const EFAULT_ERR: Errno = Errno(raven_libc_abi::errno::EFAULT as u16);
/// An invalid argument, in the C-library error domain.
const EINVAL_ERR: Errno = Errno(raven_libc_abi::errno::EINVAL as u16);

/// Serialises the job lists and the completion publication.
static LIST_LOCK: SpinLock = SpinLock::new();
/// Head of every live job (cancel and fsync ordering).
static ALL_HEAD: AtomicUsize = AtomicUsize::new(0);
/// Head of the runnable job queue.
static READY_HEAD: AtomicUsize = AtomicUsize::new(0);
/// Tail of the runnable job queue.
static READY_TAIL: AtomicUsize = AtomicUsize::new(0);
/// Number of jobs in the runnable queue.
static READY_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Completion sequence; every published request increments it and wakes the futex.
static PROGRESS: AtomicU32 = AtomicU32::new(0);
/// Work sequence; every queued job increments it and wakes an idle worker.
static WORK_SEQ: AtomicU32 = AtomicU32::new(0);
/// Number of live worker threads.
static WORKERS: AtomicUsize = AtomicUsize::new(0);
/// Process id that owns the worker pool and the job lists.
static WORKER_PID: AtomicI32 = AtomicI32::new(0);
/// Job sequence, used to order a flush after the transfers submitted before it.
static JOB_SEQ: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_os = "none")]
fn process_id() -> i32 {
    crate::process::getpid::getpid()
}

#[cfg(not(target_os = "none"))]
fn process_id() -> i32 {
    std::process::id() as i32
}

/// Drop the parent's engine state in a forked child.
///
/// POSIX `fork` does not inherit asynchronous I/O operations, and the parent's worker threads
/// do not survive the fork. The child therefore starts with empty lists and a fresh worker
/// pool. The reset runs without the list lock: a fork can copy a lock held by another thread,
/// and the child has only the calling thread. The parent's caller blocks are not touched.
fn reset_engine_for_child(pid: i32) {
    if WORKER_PID.swap(pid, Ordering::AcqRel) == pid {
        return;
    }
    let mut current = ALL_HEAD.swap(0, Ordering::AcqRel) as *mut Job;
    READY_HEAD.store(0, Ordering::Release);
    READY_TAIL.store(0, Ordering::Release);
    READY_COUNT.store(0, Ordering::Release);
    WORKERS.store(0, Ordering::Release);
    while !current.is_null() {
        // SAFETY: this is the child's private copy of the list; no worker thread survived.
        unsafe {
            let next = (*current).all_next;
            let fd = (*current).fd;
            drop(Box::from_raw(current));
            if fd >= 0 {
                let _ = crate::ffi::platform::global().close(fd);
            }
            current = next;
        }
    }
}

fn prepare_process() {
    let pid = process_id();
    if WORKER_PID.load(Ordering::Acquire) != pid {
        reset_engine_for_child(pid);
    }
}

/// An accepted open-file description.
///
/// The descriptor is a duplicate, so it keeps the accepted description alive after the caller
/// closes and reuses the original number (FreeBSD `aio_aqueue` holds the `struct file *`).
struct AcceptedFile {
    fd: c_int,
    ofd: u32,
    status: u32,
    stream: bool,
}

/// The request fields copied from the caller's control block at submission.
struct Request {
    op: c_int,
    buffer: *mut c_void,
    nbytes: usize,
    offset: i64,
    event: Sigevent,
}

/// One engine-owned request.
struct Job {
    block: *mut ControlBlock,
    all_next: *mut Job,
    all_prev: *mut Job,
    ready_next: *mut Job,
    fd: c_int,
    ofd: u32,
    op: c_int,
    seqno: usize,
    buffer: *mut c_void,
    nbytes: usize,
    offset: i64,
    event: Sigevent,
    state: c_int,
    pending: c_int,
    lio: *mut LioJob,
}

/// One `lio_listio` completion record.
struct LioJob {
    signal: Sigevent,
    notify: i32,
    mode: c_int,
    count: AtomicI32,
}

/// The fields detached from a finished job; publication touches only these.
struct Completion {
    block: *mut ControlBlock,
    value: isize,
    error: c_int,
    event: Sigevent,
    fd: c_int,
    lio: *mut LioJob,
}

fn fail(error: Errno) -> c_int {
    errno::set(error);
    -1
}

fn errno_of(error: raven_libc_platform::Errno) -> Errno {
    Errno(error.0)
}

fn number(error: Errno) -> c_int {
    i32::from(error.0)
}

fn cb_of(pointer: *mut c_void) -> *mut ControlBlock {
    pointer.cast()
}

fn err_word(cb: *mut ControlBlock) -> &'static AtomicI32 {
    // SAFETY: `cb` names the caller's live `struct aiocb`; `__err` is a four-byte, four-byte
    // aligned field there, so the atomic view is valid for the request lifetime.
    unsafe { &*core::ptr::addr_of_mut!((*cb).__err).cast::<AtomicI32>() }
}

fn ret_word(cb: *mut ControlBlock) -> &'static AtomicIsize {
    // SAFETY: `cb` names the caller's live `struct aiocb`; `__ret` is an eight-byte, eight-byte
    // aligned field there, so the atomic view is valid for the request lifetime.
    unsafe { &*core::ptr::addr_of_mut!((*cb).__ret).cast::<AtomicIsize>() }
}

fn load_error(cb: *mut ControlBlock) -> c_int {
    err_word(cb).load(Ordering::Acquire)
}

fn store_error(cb: *mut ControlBlock, error: c_int) {
    err_word(cb).store(error, Ordering::Release);
}

fn load_return(cb: *mut ControlBlock) -> isize {
    ret_word(cb).load(Ordering::Acquire)
}

fn store_return(cb: *mut ControlBlock, value: isize) {
    ret_word(cb).store(value, Ordering::Release);
}

fn all_head() -> *mut Job {
    ALL_HEAD.load(Ordering::Acquire) as *mut Job
}

fn set_all_head(job: *mut Job) {
    ALL_HEAD.store(job as usize, Ordering::Release);
}

fn ready_head() -> *mut Job {
    READY_HEAD.load(Ordering::Acquire) as *mut Job
}

fn set_ready_head(job: *mut Job) {
    READY_HEAD.store(job as usize, Ordering::Release);
}

fn ready_tail() -> *mut Job {
    READY_TAIL.load(Ordering::Acquire) as *mut Job
}

fn set_ready_tail(job: *mut Job) {
    READY_TAIL.store(job as usize, Ordering::Release);
}

fn is_sync(op: c_int) -> bool {
    matches!(op & 0xff, OP_SYNC | OP_DSYNC)
}

/// Link `job` into the live list. The caller holds [`LIST_LOCK`].
fn link_job_locked(job: *mut Job) {
    let previous = all_head();
    // SAFETY: `job` is an engine-owned node and the lock serialises the list.
    unsafe {
        (*job).all_prev = ptr::null_mut();
        (*job).all_next = previous;
        if !previous.is_null() {
            (*previous).all_prev = job;
        }
    }
    set_all_head(job);
}

/// Unlink `job` from the live list. The caller holds [`LIST_LOCK`].
fn unlink_job_locked(job: *mut Job) {
    // SAFETY: `job` is a live node under the lock.
    unsafe {
        let previous = (*job).all_prev;
        let next = (*job).all_next;
        if previous.is_null() {
            set_all_head(next);
        } else {
            (*previous).all_next = next;
        }
        if !next.is_null() {
            (*next).all_prev = previous;
        }
        (*job).all_next = ptr::null_mut();
        (*job).all_prev = ptr::null_mut();
    }
}

/// Append `job` to the runnable FIFO. The caller holds [`LIST_LOCK`].
fn ready_push_locked(job: *mut Job) {
    // SAFETY: `job` is an engine-owned node and the lock serialises the queue.
    unsafe {
        (*job).ready_next = ptr::null_mut();
    }
    let tail = ready_tail();
    if tail.is_null() {
        set_ready_head(job);
    } else {
        // SAFETY: every node in the locked queue is a live engine job.
        unsafe {
            (*tail).ready_next = job;
        }
    }
    set_ready_tail(job);
    READY_COUNT.fetch_add(1, Ordering::Release);
}

/// Remove and return the runnable head. The caller holds [`LIST_LOCK`].
fn ready_pop_locked() -> *mut Job {
    let head = ready_head();
    if head.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `head` is a live node in the locked queue.
    let next = unsafe { (*head).ready_next };
    set_ready_head(next);
    if next.is_null() {
        set_ready_tail(ptr::null_mut());
    }
    // SAFETY: `head` is a live node in the locked queue.
    unsafe {
        (*head).ready_next = ptr::null_mut();
    }
    READY_COUNT.fetch_sub(1, Ordering::Release);
    head
}

/// Unlink `job` from the runnable queue if it is still there. The caller holds [`LIST_LOCK`].
fn ready_remove_locked(job: *mut Job) {
    let mut previous: *mut Job = ptr::null_mut();
    let mut current = ready_head();
    while !current.is_null() {
        if current == job {
            // SAFETY: every node in the locked queue is a live engine job.
            let next = unsafe { (*current).ready_next };
            if previous.is_null() {
                set_ready_head(next);
            } else {
                // SAFETY: `previous` is a live node in the locked queue.
                unsafe {
                    (*previous).ready_next = next;
                }
            }
            if next.is_null() {
                set_ready_tail(previous);
            }
            // SAFETY: `current` is the live node being removed.
            unsafe {
                (*current).ready_next = ptr::null_mut();
            }
            READY_COUNT.fetch_sub(1, Ordering::Release);
            return;
        }
        previous = current;
        // SAFETY: every node in the locked queue is a live engine job.
        current = unsafe { (*current).ready_next };
    }
}

/// Place a freshly linked job on the runnable queue.
///
/// FreeBSD `aio_queue_file` defers an `LIO_SYNC`/`LIO_DSYNC` job while an earlier transfer on
/// the same file object is still queued, so the flush cannot pass the writes it must order.
/// The caller holds [`LIST_LOCK`].
fn queue_job_locked(job: *mut Job) {
    // SAFETY: `job` is a live engine job under the lock.
    let (op, ofd, seqno) = unsafe { ((*job).op, (*job).ofd, (*job).seqno) };
    if !is_sync(op) {
        ready_push_locked(job);
        return;
    }
    let mut pending = 0;
    let mut current = all_head();
    while !current.is_null() {
        // SAFETY: every node in the locked list is a live engine job.
        unsafe {
            if current != job
                && (*current).ofd == ofd
                && !is_sync((*current).op)
                && (*current).seqno < seqno
            {
                pending += 1;
            }
            current = (*current).all_next;
        }
    }
    // SAFETY: `job` is the live node being queued.
    unsafe {
        (*job).pending = pending;
    }
    if pending == 0 {
        ready_push_locked(job);
    }
}

fn linked_locked(block: *mut ControlBlock) -> bool {
    let mut current = all_head();
    while !current.is_null() {
        // SAFETY: every node in the locked list is a live engine job.
        if unsafe { (*current).block } == block {
            return true;
        }
        // SAFETY: every node in the locked list is a live engine job.
        current = unsafe { (*current).all_next };
    }
    false
}

/// Whether `block` still has a live job (used by the completion-order test).
fn linked(block: *mut ControlBlock) -> bool {
    LIST_LOCK.acquire();
    let linked = linked_locked(block);
    LIST_LOCK.release();
    linked
}

/// Take a duplicated descriptor for the submitted open-file description.
///
/// This is the userspace equivalent of the donor's `fget`/`fhold` reference: the duplicate is
/// the engine's own descriptor, so the caller closing and reusing the original number cannot
/// change what the worker operates on.
fn accept_file<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: c_int,
) -> Result<AcceptedFile, Errno> {
    let duplicate = platform.dup(fd, 0, true).map_err(errno_of)?;
    let reference = match platform.get(duplicate) {
        Ok(reference) => reference,
        Err(error) => {
            let _ = platform.close(duplicate);
            return Err(errno_of(error));
        }
    };
    let accepted = AcceptedFile {
        fd: duplicate,
        ofd: reference.index(),
        status: reference.status(),
        stream: reference.kind() != OfdKind::File,
    };
    drop(reference);
    Ok(accepted)
}

/// Release an accepted reference that never reached a job.
fn release_file(platform: &Platform<impl SysBackend, impl Lock>, file: &AcceptedFile) {
    let _ = platform.close(file.fd);
}

fn next_sequence() -> usize {
    JOB_SEQ.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
}

fn new_job(
    block: *mut ControlBlock,
    file: &AcceptedFile,
    request: Request,
    lio: *mut LioJob,
) -> *mut Job {
    Box::into_raw(Box::new(Job {
        block,
        all_next: ptr::null_mut(),
        all_prev: ptr::null_mut(),
        ready_next: ptr::null_mut(),
        fd: file.fd,
        ofd: file.ofd,
        op: request.op | if file.stream { STREAM_FLAG } else { 0 },
        seqno: next_sequence(),
        buffer: request.buffer,
        nbytes: request.nbytes,
        offset: request.offset,
        event: request.event,
        state: STATE_QUEUED,
        pending: 0,
        lio,
    }))
}

/// A caller pointer and opcode accepted into an engine job.
fn validate_request(block: *mut ControlBlock, op: c_int) -> Result<AcceptedFile, Errno> {
    // SAFETY: the caller passed a live control block and keeps it valid until completion.
    let (fd, nbytes, buffer, offset, event) = unsafe {
        (
            (*block).aio_fildes,
            (*block).aio_nbytes,
            (*block).aio_buf,
            (*block).aio_offset,
            (*block).aio_sigevent,
        )
    };

    aio::validate_notify(aio::event_notify(&event))?;
    if aio::event_notify(&event) == SIGEV_SIGNAL {
        aio::validate_signal(aio::event_signo(&event))?;
    }
    if fd < 0 {
        return Err(EBADF_ERR);
    }
    if op == LIO_READ || op == LIO_WRITE {
        aio::validate_nbytes(nbytes)?;
        aio::validate_buffer(buffer.is_null(), nbytes)?;
        aio::validate_offset(op, offset)?;
    }

    let platform = crate::ffi::platform::global();
    let file = accept_file(platform, fd)?;
    let mode = file.status & O_ACCMODE as u32;
    let readable = mode == 0 || mode == O_RDWR as u32;
    let writable = mode == O_WRONLY as u32 || mode == O_RDWR as u32;
    let allowed = match op {
        LIO_READ => readable,
        LIO_WRITE => writable,
        _ => true,
    };
    if !allowed {
        release_file(platform, &file);
        return Err(EBADF_ERR);
    }
    Ok(file)
}

/// Perform one encoded operation against the accepted descriptor.
fn perform<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: c_int,
    encoded: c_int,
    buffer: *mut c_void,
    nbytes: usize,
    offset: i64,
) -> (isize, c_int) {
    let stream = encoded & STREAM_FLAG != 0;
    let result = match encoded & 0xff {
        OP_READ => {
            if nbytes == 0 {
                platform.read(fd, &mut [])
            } else {
                // SAFETY: the caller promised `nbytes` writable bytes at `buffer` until the
                // request completes.
                let slice = unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), nbytes) };
                if stream {
                    platform.read(fd, slice)
                } else {
                    platform.pread(fd, slice, offset)
                }
            }
        }
        OP_WRITE => {
            if nbytes == 0 {
                platform.write(fd, &[])
            } else {
                // SAFETY: the caller promised `nbytes` readable bytes at `buffer` until the
                // request completes.
                let slice = unsafe { core::slice::from_raw_parts(buffer.cast::<u8>(), nbytes) };
                if stream {
                    platform.write(fd, slice)
                } else {
                    platform.pwrite(fd, slice, offset)
                }
            }
        }
        OP_SYNC | OP_DSYNC => platform.fsync(fd).map(|()| 0),
        _ => return (-1, number(EINVAL_ERR)),
    };
    match result {
        Ok(count) => match isize::try_from(count) {
            Ok(value) => (value, 0),
            Err(_) => (-1, number(EINVAL_ERR)),
        },
        Err(error) => (-1, number(errno_of(error))),
    }
}

fn wake() {
    PROGRESS.fetch_add(1, Ordering::Release);
    let _ = raven_libc_sys::sys::futex_wake(&PROGRESS, u32::MAX);
}

fn wake_workers() {
    let _ = raven_libc_sys::sys::futex_wake(&WORK_SEQ, u32::MAX);
}

fn now_ns() -> u64 {
    match raven_libc_sys::sys::clock_get(KERNEL_CLOCK_MONOTONIC) {
        Ok(time) => (time.tv_sec.max(0) as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(time.tv_nsec.max(0) as u64),
        Err(_) => 0,
    }
}

fn signal_completion(event: &Sigevent) {
    if aio::event_notify(event) != SIGEV_SIGNAL {
        return;
    }
    #[cfg(target_os = "none")]
    {
        let value = aio::event_value(event);
        // The caller's `sigev_signo` was validated at submission. A provider that cannot queue
        // the signal leaves the completion state intact, exactly as the donor does when the
        // notification path fails after the transfer.
        let _ = raven_libc_signal::sigqueue(
            &raven_libc_signal::SysKernel,
            crate::process::getpid::getpid(),
            aio::event_signo(event),
            value,
        );
    }
}

/// Reject a request synchronously, recording the FreeBSD `aio_error` answer in the block.
fn reject(block: *mut ControlBlock, error: Errno) -> c_int {
    store_return(block, -1);
    store_error(block, number(error));
    fail(error)
}

unsafe extern "C" {
    fn pthread_create(
        thread: *mut usize,
        attr: *const c_void,
        start: Option<extern "C" fn(*mut c_void) -> *mut c_void>,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_detach(thread: usize) -> c_int;
}

fn spawn_worker() -> bool {
    let previous = WORKERS.fetch_add(1, Ordering::AcqRel);
    if previous >= MAX_WORKERS {
        WORKERS.fetch_sub(1, Ordering::AcqRel);
        return previous > 0;
    }
    let mut thread = 0usize;
    // SAFETY: the worker entry has the pthread ABI; the worker owns its argument (none).
    let result = unsafe { pthread_create(&mut thread, ptr::null(), Some(worker), ptr::null_mut()) };
    if result != 0 {
        WORKERS.fetch_sub(1, Ordering::AcqRel);
        return false;
    }
    // SAFETY: the thread value came from a successful `pthread_create`.
    unsafe {
        let _ = pthread_detach(thread);
    }
    true
}

/// Ensure at least one worker exists and grow the pool while work is backed up.
fn ensure_workers() -> bool {
    let workers = WORKERS.load(Ordering::Acquire);
    if workers == 0 {
        if !spawn_worker() {
            return false;
        }
    } else if READY_COUNT.load(Ordering::Acquire) > workers && workers < MAX_WORKERS {
        let _ = spawn_worker();
    }
    wake_workers();
    WORKERS.load(Ordering::Acquire) > 0
}

/// The reusable worker loop. It drains the runnable queue in submission order per worker.
extern "C" fn worker(_argument: *mut c_void) -> *mut c_void {
    loop {
        let mut cancelled = false;
        let job = loop {
            LIST_LOCK.acquire();
            let candidate = ready_pop_locked();
            if !candidate.is_null() {
                // SAFETY: the lock serialises the state word of a live job.
                unsafe {
                    if (*candidate).state == STATE_CANCEL {
                        cancelled = true;
                    } else {
                        (*candidate).state = STATE_RUNNING;
                    }
                }
            }
            LIST_LOCK.release();
            if !candidate.is_null() {
                break candidate;
            }
            let sequence = WORK_SEQ.load(Ordering::Acquire);
            LIST_LOCK.acquire();
            let empty = ready_head().is_null();
            LIST_LOCK.release();
            if empty {
                let _ = raven_libc_sys::sys::futex_wait(&WORK_SEQ, sequence, 0);
            }
        };

        let (value, error) = if cancelled {
            (-1, number(aio::ECANCELED))
        } else {
            // SAFETY: the job is live, running and owned by this worker; the request fields
            // are immutable until completion.
            let (encoded, fd, buffer, nbytes, offset) = unsafe {
                (
                    (*job).op,
                    (*job).fd,
                    (*job).buffer,
                    (*job).nbytes,
                    (*job).offset,
                )
            };
            let platform = crate::ffi::platform::global();
            perform(platform, fd, encoded, buffer, nbytes, offset)
        };
        finish(job, value, error);
    }
}

/// A job became runnable because its preceding transfers finished.
fn release_pending_flushes_locked(finished: *mut Job) {
    // SAFETY: `finished` is a live node under the lock.
    let (op, ofd, seqno) = unsafe { ((*finished).op, (*finished).ofd, (*finished).seqno) };
    if is_sync(op) {
        return;
    }
    let mut current = all_head();
    while !current.is_null() {
        // SAFETY: every node in the locked list is a live engine job.
        unsafe {
            let next = (*current).all_next;
            if is_sync((*current).op)
                && (*current).ofd == ofd
                && (*current).seqno > seqno
                && (*current).pending > 0
            {
                (*current).pending -= 1;
                if (*current).pending == 0 {
                    ready_push_locked(current);
                }
            }
            current = next;
        }
    }
}

/// Detach and free the engine job, leaving only the fields needed for publication.
fn detach_job(job: *mut Job, value: isize, error: c_int) -> Completion {
    LIST_LOCK.acquire();
    ready_remove_locked(job);
    unlink_job_locked(job);
    release_pending_flushes_locked(job);
    // SAFETY: the job is live, linked under the lock and now owned by this thread.
    let (block, event, fd, lio) = unsafe { ((*job).block, (*job).event, (*job).fd, (*job).lio) };
    LIST_LOCK.release();
    // SAFETY: the job was unlinked and no worker still owns it.
    drop(unsafe { Box::from_raw(job) });
    Completion {
        block,
        value,
        error,
        event,
        fd,
        lio,
    }
}

/// Publish the caller-visible completion after the job is unlinked.
///
/// The list lock makes the publication atomic with respect to `aio_error`; the caller fields are
/// the last storage the engine touches. Wakeups and notifications are a separate step so the
/// stored state is already final when a waiter observes it.
fn publish(completion: &Completion) {
    LIST_LOCK.acquire();
    store_return(completion.block, completion.value);
    store_error(completion.block, completion.error);
    LIST_LOCK.release();
}

/// Wake suspended callers and deliver the completion notification.
fn announce(completion: &Completion) {
    wake();
    signal_completion(&completion.event);
    if !completion.lio.is_null() {
        lio_done(completion.lio);
    }
}

fn finish(job: *mut Job, value: isize, error: c_int) {
    let completion = detach_job(job, value, error);
    if completion.fd >= 0 {
        let _ = crate::ffi::platform::global().close(completion.fd);
    }
    publish(&completion);
    announce(&completion);
}

/// Release one `lio_listio` reference; the last one signals a nowait list.
fn lio_done(lio: *mut LioJob) {
    // SAFETY: `lio` is a live list job until its count reaches zero.
    let previous = unsafe { (*lio).count.fetch_sub(1, Ordering::AcqRel) };
    if previous != 1 {
        return;
    }
    // SAFETY: the count reached zero, so every job has released its reference.
    unsafe {
        if (*lio).mode == LIO_NOWAIT {
            if (*lio).notify == SIGEV_SIGNAL {
                signal_completion(&(*lio).signal);
            }
            drop(Box::from_raw(lio));
        }
    }
}

/// Wait for a `LIO_WAIT` list to drain, then free it.
fn lio_wait(lio: *mut LioJob) {
    loop {
        // SAFETY: `lio` is a live list job until this function frees it.
        if unsafe { (*lio).count.load(Ordering::Acquire) } == 0 {
            break;
        }
        let sequence = PROGRESS.load(Ordering::Acquire);
        // SAFETY: as above.
        if unsafe { (*lio).count.load(Ordering::Acquire) } == 0 {
            break;
        }
        let _ = raven_libc_sys::sys::futex_wait(&PROGRESS, sequence, 0);
    }
    // SAFETY: the count is zero and no job still references the list.
    drop(unsafe { Box::from_raw(lio) });
}

/// Queue one validated request; the caller owns the synchronous rejection.
fn enqueue(block: *mut ControlBlock, op: c_int, lio: *mut LioJob) -> Result<(), Errno> {
    prepare_process();
    let file = validate_request(block, op)?;
    let encoded = match op {
        LIO_READ => OP_READ,
        LIO_WRITE => OP_WRITE,
        O_SYNC => OP_SYNC,
        O_DSYNC => OP_DSYNC,
        _ => {
            release_file(crate::ffi::platform::global(), &file);
            return Err(EINVAL_ERR);
        }
    };
    let (buffer, nbytes, offset, event) = {
        // SAFETY: `block` is live and `validate_request` has read it under the same contract.
        unsafe {
            (
                (*block).aio_buf,
                (*block).aio_nbytes,
                (*block).aio_offset,
                (*block).aio_sigevent,
            )
        }
    };
    let job = new_job(
        block,
        &file,
        Request {
            op: encoded,
            buffer,
            nbytes,
            offset,
            event,
        },
        lio,
    );
    let mut duplicate = false;
    LIST_LOCK.acquire();
    if linked_locked(block) {
        duplicate = true;
    } else {
        // SAFETY: `block` is the live caller control block; the lock serialises the fields.
        unsafe {
            (*block).__lock[0] = STATE_QUEUED;
            (*block).__lock[1] = (*job).op;
            (*block).__td = ptr::null_mut();
        }
        store_return(block, -1);
        store_error(block, number(aio::EINPROGRESS));
        link_job_locked(job);
        queue_job_locked(job);
    }
    LIST_LOCK.release();

    if duplicate {
        // SAFETY: `job` was never linked; the accepted descriptor still belongs to this call.
        drop(unsafe { Box::from_raw(job) });
        release_file(crate::ffi::platform::global(), &file);
        return Err(aio::EAGAIN);
    }

    if !ensure_workers() {
        LIST_LOCK.acquire();
        ready_remove_locked(job);
        unlink_job_locked(job);
        LIST_LOCK.release();
        // SAFETY: `job` was removed from every list and no worker owns it.
        drop(unsafe { Box::from_raw(job) });
        release_file(crate::ffi::platform::global(), &file);
        return Err(aio::EAGAIN);
    }
    Ok(())
}

/// Submit one asynchronous read or write (`aio_read` or `aio_write`).
///
/// # Safety
/// `pointer` is NULL or a live caller-owned `struct aiocb`; the block and the buffer stay valid
/// until the caller observes completion through `aio_error`.
pub(crate) unsafe fn submit(pointer: *mut c_void, op: c_int) -> c_int {
    if pointer.is_null() {
        return fail(EINVAL_ERR);
    }
    let block = cb_of(pointer);
    if op != LIO_READ && op != LIO_WRITE {
        return reject(block, EINVAL_ERR);
    }
    match enqueue(block, op, ptr::null_mut()) {
        Ok(()) => 0,
        Err(error) => reject(block, error),
    }
}

/// Submit one asynchronous flush (`aio_fsync`).
///
/// # Safety
/// `pointer` is NULL or a live caller-owned `struct aiocb`; the block stays valid until the
/// caller observes completion.
pub(crate) unsafe fn submit_fsync(pointer: *mut c_void, op: c_int) -> c_int {
    if pointer.is_null() {
        return fail(EINVAL_ERR);
    }
    let block = cb_of(pointer);
    if let Err(error) = aio::validate_fsync_op(op) {
        return reject(block, error);
    }
    match enqueue(block, op, ptr::null_mut()) {
        Ok(()) => 0,
        Err(error) => reject(block, error),
    }
}

/// `lio_listio`'s queue engine.
///
/// # Safety
/// `list` is NULL or points to `nent` caller-owned block pointers; `event` is NULL or readable.
pub(crate) unsafe fn list(
    mode: c_int,
    list: *const *mut c_void,
    nent: c_int,
    event: *mut c_void,
) -> c_int {
    if let Err(error) = aio::validate_mode(mode) {
        return fail(error);
    }
    if let Err(error) = aio::validate_count(nent) {
        return fail(error);
    }
    if nent > 0 && list.is_null() {
        return fail(EFAULT_ERR);
    }

    let mut signal = Sigevent::ZERO;
    let mut notify = SIGEV_NONE;
    if mode == LIO_NOWAIT && !event.is_null() {
        // SAFETY: the caller supplied a readable `struct sigevent`.
        signal = unsafe { ptr::read_unaligned(event.cast::<Sigevent>()) };
        notify = aio::event_notify(&signal);
        if let Err(error) = aio::validate_notify(notify) {
            return fail(error);
        }
        if notify == SIGEV_SIGNAL {
            if let Err(error) = aio::validate_signal(aio::event_signo(&signal)) {
                return fail(error);
            }
        }
    }

    let lio = Box::into_raw(Box::new(LioJob {
        signal,
        notify,
        mode,
        count: AtomicI32::new(1),
    }));

    let mut not_queued = 0;
    let mut failed = 0;
    for index in 0..nent {
        // SAFETY: the caller granted `nent` readable block pointers.
        let pointer = unsafe { *list.add(index as usize) };
        if pointer.is_null() {
            continue;
        }
        let block = cb_of(pointer);
        // SAFETY: `block` is a live caller control block for this list entry.
        let opcode = unsafe { (*block).aio_lio_opcode };
        match opcode {
            LIO_NOP => {}
            LIO_READ | LIO_WRITE => match enqueue(block, opcode, lio) {
                Ok(()) => {}
                Err(error) => {
                    reject(block, error);
                    if error == aio::EAGAIN {
                        not_queued += 1;
                    } else {
                        failed += 1;
                    }
                }
            },
            _ => {
                reject(block, EINVAL_ERR);
                failed += 1;
            }
        }
    }
    lio_done(lio);
    if mode == LIO_WAIT {
        lio_wait(lio);
    }

    if failed > 0 {
        fail(aio::EIO)
    } else if not_queued > 0 {
        fail(aio::EAGAIN)
    } else {
        0
    }
}

/// `aio_error`: the recorded completion error.
///
/// # Safety
/// `pointer` is NULL or a live caller-owned `struct aiocb`.
pub(crate) unsafe fn error(pointer: *const c_void) -> c_int {
    if pointer.is_null() {
        return fail(EINVAL_ERR);
    }
    let block = pointer.cast::<c_void>().cast::<ControlBlock>() as *mut ControlBlock;
    LIST_LOCK.acquire();
    let value = load_error(block);
    LIST_LOCK.release();
    value
}

/// `aio_return`: the recorded completion value.
///
/// # Safety
/// `pointer` is NULL or a live caller-owned `struct aiocb`.
pub(crate) unsafe fn value(pointer: *mut c_void) -> isize {
    if pointer.is_null() {
        let _ = fail(EINVAL_ERR);
        return -1;
    }
    load_return(cb_of(pointer))
}

/// `aio_cancel`: cancel queued blocks on `fd`, or the one named block.
///
/// # Safety
/// `pointer` is NULL or a live caller-owned `struct aiocb`.
pub(crate) unsafe fn cancel(fd: c_int, pointer: *mut c_void) -> c_int {
    prepare_process();
    if fd < 0 {
        return fail(EBADF_ERR);
    }
    let platform = crate::ffi::platform::global();
    let reference = match platform.get(fd) {
        Ok(reference) => reference,
        Err(error) => return fail(errno_of(error)),
    };
    let ofd = reference.index();
    drop(reference);

    let target = pointer.cast::<ControlBlock>();
    let mut cancelled = false;
    let mut not_cancelled = false;
    LIST_LOCK.acquire();
    let mut current = all_head();
    while !current.is_null() {
        // SAFETY: every node in the locked list is a live engine job.
        unsafe {
            let next = (*current).all_next;
            let matches = (*current).ofd == ofd && (target.is_null() || (*current).block == target);
            if matches {
                match (*current).state {
                    STATE_QUEUED => {
                        (*current).state = STATE_CANCEL;
                        cancelled = true;
                    }
                    STATE_RUNNING => not_cancelled = true,
                    _ => {}
                }
            }
            current = next;
        }
    }
    LIST_LOCK.release();

    if target.is_null() {
        aio::cancel_code(cancelled, not_cancelled)
    } else if cancelled {
        AIO_CANCELED
    } else if not_cancelled {
        AIO_NOTCANCELED
    } else {
        AIO_ALLDONE
    }
}

/// `aio_suspend`: wait until one listed block leaves `EINPROGRESS`.
///
/// # Safety
/// `list` is NULL or points to `count` caller-owned block pointers; `timeout` is NULL or
/// readable.
pub(crate) unsafe fn suspend(
    list: *const *const c_void,
    count: c_int,
    timeout: *const Timespec,
) -> c_int {
    prepare_process();
    if count < 0 {
        return fail(EINVAL_ERR);
    }
    if count == 0 {
        return 0;
    }
    if list.is_null() {
        return fail(EFAULT_ERR);
    }
    let count = count as usize;
    // SAFETY: the caller granted `count` readable pointers.
    let list = unsafe { core::slice::from_raw_parts(list, count) };

    let deadline = if timeout.is_null() {
        None
    } else {
        // SAFETY: the caller's readable timeout record.
        let timeout = unsafe { *timeout };
        if timeout.tv_sec < 0 || timeout.tv_nsec < 0 || timeout.tv_nsec >= 1_000_000_000 {
            return fail(EINVAL_ERR);
        }
        let relative = (timeout.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(timeout.tv_nsec as u64);
        Some(now_ns().saturating_add(relative))
    };

    loop {
        if completed(list) {
            return 0;
        }
        let sequence = PROGRESS.load(Ordering::Acquire);
        if completed(list) {
            return 0;
        }
        let wait = match deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_sub(now_ns());
                if remaining == 0 {
                    return fail(aio::EAGAIN);
                }
                remaining
            }
            None => 0,
        };
        match raven_libc_sys::sys::futex_wait(&PROGRESS, sequence, wait) {
            Ok(()) => {}
            Err(error) if error.0 == aio::ETIMEDOUT.0 => return fail(aio::EAGAIN),
            Err(error) if error.0 == aio::EINTR.0 => {
                if completed(list) {
                    return 0;
                }
                return fail(aio::EINTR);
            }
            Err(_) => {}
        }
    }
}

fn completed(list: &[*const c_void]) -> bool {
    LIST_LOCK.acquire();
    let mut pending = false;
    let mut done = false;
    for pointer in list {
        if pointer.is_null() {
            continue;
        }
        let block = pointer.cast::<c_void>().cast::<ControlBlock>() as *mut ControlBlock;
        if load_error(block) != number(aio::EINPROGRESS) {
            done = true;
            break;
        }
        pending = true;
    }
    LIST_LOCK.release();
    done || !pending
}

#[cfg(test)]
#[path = "aio_engine_ut.rs"]
mod tests;
