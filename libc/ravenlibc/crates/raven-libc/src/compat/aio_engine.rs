// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: the userspace completion model follows musl:src/aio/aio.c and
// musl:src/aio/aio_suspend.c @ 7813e9119eb5fe681b6750b8a033a0490bca0941 (MIT); the submission
// errors and the `aio_cancel` result words follow FreeBSD sys/kern/vfs_aio.c
// (`aio_aqueue`, `sys_aio_cancel`) @ 133344405f532bd54ff3629a77d4c4e062f01fdb (BSD-2-Clause).
//
//! The POSIX AIO engine: one detached worker per submitted control block.
//!
//! The kernel has no asynchronous-I/O primitive. This engine uses the existing file primitives
//! (`pread`/`pwrite` for a regular file, `read`/`write` for a stream, `fsync` for the sync
//! operations), the pthread seam for the workers, and one process-wide futex word as the
//! completion event that `aio_suspend` waits on. The caller owns the control block and the
//! buffer for the whole request, exactly as POSIX requires.
//!
//! Pending blocks are linked through the implementation-private `__next`/`__prev` fields. The
//! `__lock[0]` word is the queue state (queued, running, cancel requested) and `__lock[1]` is the
//! encoded operation plus the stream flag. `__td` is unused because a running transfer is not
//! interrupted: `aio_cancel` cancels a block that has not started and reports `AIO_NOTCANCELED`
//! for one that has, which is the FreeBSD result vocabulary.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicIsize, AtomicU32, AtomicUsize, Ordering};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::fcntl::{O_ACCMODE, O_DSYNC, O_RDWR, O_SYNC, O_WRONLY};
use raven_libc_abi::signal::{SIGEV_NONE, SIGEV_SIGNAL};
use raven_libc_abi::structs::{Sigevent, Timespec};
use raven_libc_ipc::aio::{
    self, AIO_ALLDONE, AIO_CANCELED, AIO_NOTCANCELED, ControlBlock, LIO_READ, LIO_WRITE,
};
use raven_libc_platform::OfdKind;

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
/// `__lock[1]` bit: the descriptor has no file position (stream).
const STREAM_FLAG: c_int = 0x100;

/// The kernel's monotonic clock number (see `time/alarm.rs`).
const KERNEL_CLOCK_MONOTONIC: u32 = 1;

/// A bad descriptor, in the C-library error domain.
const EBADF_ERR: Errno = Errno(raven_libc_abi::errno::EBADF as u16);
/// A bad caller pointer, in the C-library error domain.
const EFAULT_ERR: Errno = Errno(raven_libc_abi::errno::EFAULT as u16);
/// An invalid argument, in the C-library error domain.
const EINVAL_ERR: Errno = Errno(raven_libc_abi::errno::EINVAL as u16);

/// Serialises the pending list and the control-block state words.
static LIST_LOCK: SpinLock = SpinLock::new();
/// Head of the pending list (`*mut ControlBlock` as `usize`).
static HEAD: AtomicUsize = AtomicUsize::new(0);
/// Completion sequence; every completed request increments it and wakes the futex.
static PROGRESS: AtomicU32 = AtomicU32::new(0);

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

fn head() -> *mut ControlBlock {
    HEAD.load(Ordering::Acquire) as *mut ControlBlock
}

fn set_head(block: *mut ControlBlock) {
    HEAD.store(block as usize, Ordering::Release);
}

/// Link `block` at the head of the pending list. The caller holds [`LIST_LOCK`].
fn link_locked(block: *mut ControlBlock) {
    let previous = head();
    // SAFETY: `block` is the caller's live control block and the lock serialises the list.
    unsafe {
        (*block).__prev = ptr::null_mut();
        (*block).__next = previous;
        if !previous.is_null() {
            (*previous).__prev = block;
        }
    }
    set_head(block);
}

/// Unlink `block` from the pending list. The caller holds [`LIST_LOCK`].
fn unlink_locked(block: *mut ControlBlock) {
    // SAFETY: `block` is linked in the list protected by the lock.
    unsafe {
        let previous = (*block).__prev;
        let next = (*block).__next;
        if previous.is_null() {
            set_head(next);
        } else {
            (*previous).__next = next;
        }
        if !next.is_null() {
            (*next).__prev = previous;
        }
        (*block).__next = ptr::null_mut();
        (*block).__prev = ptr::null_mut();
    }
}

fn linked_locked(block: *mut ControlBlock) -> bool {
    let mut current = head();
    while !current.is_null() {
        if current == block {
            return true;
        }
        // SAFETY: every node in the locked list is a live control block.
        current = unsafe { (*current).__next };
    }
    false
}

/// Record the completion fields and unlink. The caller holds [`LIST_LOCK`].
fn finish_locked(block: *mut ControlBlock, value: isize, error: c_int) {
    store_return(block, value);
    store_error(block, error);
    unlink_locked(block);
}

fn wake() {
    PROGRESS.fetch_add(1, Ordering::Release);
    let _ = raven_libc_sys::sys::futex_wake(&PROGRESS, u32::MAX);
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

/// Read the request fields and validate the descriptor access mode.
///
/// Returns the encoded operation and the stream flag, or the synchronous rejection.
fn validate_request(block: *mut ControlBlock, op: c_int) -> Result<(c_int, c_int), Errno> {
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
    let reference = platform.get(fd).map_err(errno_of)?;
    let kind = reference.kind();
    let status = reference.status();
    drop(reference);

    let mode = status & O_ACCMODE as u32;
    let readable = mode == 0 || mode == O_RDWR as u32;
    let writable = mode == O_WRONLY as u32 || mode == O_RDWR as u32;
    match op {
        LIO_READ if !readable => return Err(EBADF_ERR),
        LIO_WRITE if !writable => return Err(EBADF_ERR),
        _ => {}
    }

    let encoded = match op {
        LIO_READ => OP_READ,
        LIO_WRITE => OP_WRITE,
        O_SYNC => OP_SYNC,
        O_DSYNC => OP_DSYNC,
        _ => return Err(EINVAL_ERR),
    };
    let stream = kind != OfdKind::File;
    Ok((encoded, if stream { STREAM_FLAG } else { 0 }))
}

/// Perform one encoded operation. The caller owns a valid buffer for `nbytes`.
fn perform(
    encoded: c_int,
    fd: c_int,
    buffer: *mut c_void,
    nbytes: usize,
    offset: i64,
) -> (isize, c_int) {
    let platform = crate::ffi::platform::global();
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

extern "C" fn worker(argument: *mut c_void) -> *mut c_void {
    let block = cb_of(argument);
    // SAFETY: `block` is the live control block linked by `submit`; the request fields are
    // immutable until completion.
    let (encoded, fd, buffer, nbytes, offset, event) = unsafe {
        (
            (*block).__lock[1],
            (*block).aio_fildes,
            (*block).aio_buf,
            (*block).aio_nbytes,
            (*block).aio_offset,
            (*block).aio_sigevent,
        )
    };

    LIST_LOCK.acquire();
    // SAFETY: the lock serialises the state word.
    let started = unsafe {
        if (*block).__lock[0] == STATE_CANCEL {
            false
        } else {
            (*block).__lock[0] = STATE_RUNNING;
            true
        }
    };
    LIST_LOCK.release();

    let (value, error) = if started {
        perform(encoded, fd, buffer, nbytes, offset)
    } else {
        (-1, number(aio::ECANCELED))
    };

    LIST_LOCK.acquire();
    finish_locked(block, value, error);
    LIST_LOCK.release();
    wake();
    signal_completion(&event);
    ptr::null_mut()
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
    if op == LIO_READ || op == LIO_WRITE {
        submit_validated(block, op)
    } else {
        reject(block, EINVAL_ERR)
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
    match aio::validate_fsync_op(op) {
        Ok(()) => submit_validated(block, op),
        Err(error) => reject(block, error),
    }
}

fn submit_validated(block: *mut ControlBlock, op: c_int) -> c_int {
    let encoded = match validate_request(block, op) {
        Ok((operation, stream)) => operation | stream,
        Err(error) => return reject(block, error),
    };

    LIST_LOCK.acquire();
    let duplicate = linked_locked(block);
    if !duplicate {
        // SAFETY: `block` is the live caller control block; the lock serialises the fields.
        unsafe {
            (*block).__lock[0] = STATE_QUEUED;
            (*block).__lock[1] = encoded;
            (*block).__td = ptr::null_mut();
        }
        store_return(block, -1);
        store_error(block, number(aio::EINPROGRESS));
        link_locked(block);
    }
    LIST_LOCK.release();

    if duplicate {
        return reject(block, aio::EAGAIN);
    }

    let mut thread = 0usize;
    // SAFETY: the worker entry has the pthread ABI and `block` stays live until completion.
    let result = unsafe {
        pthread_create(
            &mut thread,
            ptr::null(),
            Some(worker),
            block.cast::<c_void>(),
        )
    };
    if result != 0 {
        LIST_LOCK.acquire();
        if linked_locked(block) {
            unlink_locked(block);
        }
        LIST_LOCK.release();
        return reject(block, aio::EAGAIN);
    }
    // SAFETY: the thread value came from a successful `pthread_create`.
    unsafe {
        let _ = pthread_detach(thread);
    }
    0
}

/// `aio_error`: the recorded completion error.
///
/// # Safety
/// `pointer` is NULL or a live caller-owned `struct aiocb`.
pub(crate) unsafe fn error(pointer: *const c_void) -> c_int {
    if pointer.is_null() {
        return fail(EINVAL_ERR);
    }
    load_error(pointer.cast::<c_void>().cast::<ControlBlock>() as *mut ControlBlock)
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
    if fd < 0 {
        return fail(EBADF_ERR);
    }
    let platform = crate::ffi::platform::global();
    if platform.get(fd).is_err() {
        return fail(EBADF_ERR);
    }

    let target = pointer.cast::<ControlBlock>();
    let mut cancelled = false;
    let mut not_cancelled = false;
    LIST_LOCK.acquire();
    let mut current = head();
    while !current.is_null() {
        // SAFETY: every node in the locked list is a live control block.
        let next = unsafe { (*current).__next };
        let matches =
            unsafe { (*current).aio_fildes == fd && (target.is_null() || current == target) };
        if matches {
            // SAFETY: the lock serialises the state word.
            unsafe {
                match (*current).__lock[0] {
                    STATE_QUEUED => {
                        (*current).__lock[0] = STATE_CANCEL;
                        cancelled = true;
                    }
                    STATE_RUNNING => not_cancelled = true,
                    _ => {}
                }
            }
        }
        current = next;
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
    let mut pending = false;
    for pointer in list {
        if pointer.is_null() {
            continue;
        }
        let block = pointer.cast::<c_void>().cast::<ControlBlock>() as *mut ControlBlock;
        if load_error(block) != number(aio::EINPROGRESS) {
            return true;
        }
        pending = true;
    }
    !pending
}

#[cfg(test)]
#[path = "aio_engine_ut.rs"]
mod tests;
