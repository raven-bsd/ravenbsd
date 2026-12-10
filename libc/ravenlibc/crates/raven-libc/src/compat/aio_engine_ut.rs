// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Engine-local checks for the operation encoding, the state words, the accepted-file
//! ownership and the completion publication order.

use raven_libc_platform::{FakeSys, Platform};

use super::*;

#[test]
fn operation_codes_fit_below_the_stream_flag() {
    for operation in [OP_READ, OP_WRITE, OP_SYNC, OP_DSYNC] {
        assert_eq!(operation & STREAM_FLAG, 0);
    }
    assert_eq!(OP_READ, 0);
    assert_eq!(OP_WRITE, 1);
    assert_eq!(OP_SYNC, 2);
    assert_eq!(OP_DSYNC, 3);
}

#[test]
fn state_words_are_distinct_and_do_not_alias_an_operation() {
    assert_ne!(STATE_QUEUED, STATE_RUNNING);
    assert_ne!(STATE_RUNNING, STATE_CANCEL);
    assert_ne!(STATE_QUEUED, STATE_CANCEL);
    for state in [STATE_QUEUED, STATE_RUNNING, STATE_CANCEL] {
        assert_eq!(state & STREAM_FLAG, 0);
    }
}

#[test]
fn errno_conversion_preserves_the_native_number() {
    assert_eq!(number(aio::EINPROGRESS), i32::from(aio::EINPROGRESS.0));
    assert_eq!(number(aio::ECANCELED), i32::from(aio::ECANCELED.0));
    assert_eq!(number(aio::EAGAIN), i32::from(aio::EAGAIN.0));
}

/// A queued request must own the accepted file, not the caller's integer descriptor.
///
/// FreeBSD `sys/kern/vfs_aio.c::aio_aqueue` takes a `struct file *` reference with `fget`
/// before it queues the job and `aio_process_rw` uses that reference. The test submits against
/// one file, closes the descriptor and reuses the number for a different file before the
/// worker runs. The accepted file must still be the one the caller submitted.
#[test]
fn queued_aio_keeps_the_accepted_file_after_fd_reuse() {
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.file(b"/accepted", b"accepted-file");
    fake.file(b"/reused", b"reused-file");
    let platform = Platform::new(fake);

    let opened = platform.open(b"/accepted", O_RDWR as u32, 0);
    assert!(opened.is_ok(), "open accepted file");
    let Ok(fd) = opened else { return };
    let accepted = accept_file(&platform, fd);
    assert!(accepted.is_ok(), "accept the submitted file");
    let Ok(accepted) = accepted else { return };
    let _ = platform.close(fd);

    let reused = platform.open(b"/reused", O_RDWR as u32, 0);
    assert!(reused.is_ok(), "open the reused number");
    let Ok(reused) = reused else { return };
    assert_eq!(reused, fd, "the integer descriptor number is reused");

    let mut buffer = [0u8; 13];
    let (value, error) = perform(
        &platform,
        accepted.fd,
        OP_READ,
        buffer.as_mut_ptr().cast::<c_void>(),
        buffer.len(),
        0,
    );
    assert_eq!(error, 0);
    assert_eq!(value, 13);
    assert_eq!(&buffer, b"accepted-file");

    let _ = platform.close(accepted.fd);
}

/// An `LIO_SYNC` job must stay queued until the earlier transfer on the same accepted file
/// finishes. FreeBSD `aio_queue_file` sets `KAIOCB_CHECKSYNC` on the earlier job and counts it
/// in `job->pending`; the flush moves to the ready list only when that count reaches zero.
#[test]
fn flush_waits_for_the_earlier_transfer_on_the_same_file() {
    let accepted = AcceptedFile {
        fd: -1,
        ofd: 7,
        status: 0,
        stream: false,
    };
    // SAFETY: the all-zero control-block record is valid for the test.
    let transfer_block = Box::into_raw(Box::new(unsafe {
        core::mem::MaybeUninit::<ControlBlock>::zeroed().assume_init()
    }));
    // SAFETY: the all-zero control-block record is valid for the test.
    let flush_block = Box::into_raw(Box::new(unsafe {
        core::mem::MaybeUninit::<ControlBlock>::zeroed().assume_init()
    }));
    let transfer = new_job(
        transfer_block,
        &accepted,
        Request {
            op: OP_WRITE,
            buffer: ptr::null_mut(),
            nbytes: 0,
            offset: 0,
            event: Sigevent::ZERO,
        },
        ptr::null_mut(),
    );
    let flush = new_job(
        flush_block,
        &accepted,
        Request {
            op: OP_SYNC,
            buffer: ptr::null_mut(),
            nbytes: 0,
            offset: 0,
            event: Sigevent::ZERO,
        },
        ptr::null_mut(),
    );

    LIST_LOCK.acquire();
    link_job_locked(transfer);
    queue_job_locked(transfer);
    link_job_locked(flush);
    queue_job_locked(flush);
    let flush_pending = unsafe { (*flush).pending };
    let ready_after_submit = READY_COUNT.load(Ordering::Acquire);
    LIST_LOCK.release();

    assert_eq!(flush_pending, 1);
    assert_eq!(ready_after_submit, 1, "only the transfer is runnable");

    let _transfer_completion = detach_job(transfer, 4, 0);
    let flush_pending = unsafe { (*flush).pending };
    assert_eq!(flush_pending, 0);
    assert_eq!(
        READY_COUNT.load(Ordering::Acquire),
        1,
        "the flush becomes runnable after the transfer finishes"
    );

    let _flush_completion = detach_job(flush, 0, 0);
    assert_eq!(READY_COUNT.load(Ordering::Acquire), 0);

    // SAFETY: both records came from `Box::into_raw` above and the jobs no longer own them.
    unsafe {
        drop(Box::from_raw(transfer_block));
        drop(Box::from_raw(flush_block));
    }
}

/// Completion is published only after the job leaves the queue and all caller-storage access
/// is finished. FreeBSD `aio_complete` removes the job under the AIO lock and the user-visible
/// `aio_error`/`aio_return` answer is read from the job state, never from a block the engine
/// still links.
#[test]
fn completion_is_published_after_the_caller_block_is_unlinked() {
    let block = Box::into_raw(Box::new(
        // SAFETY: `ControlBlock` is a C record of integers, pointers and a byte array; the
        // all-zero byte pattern is a valid value for every field.
        unsafe { core::mem::MaybeUninit::<ControlBlock>::zeroed().assume_init() },
    ));
    // SAFETY: `block` is the live test control block.
    unsafe {
        (*block).aio_fildes = 12;
        (*block).__next = 0x5a5a_5a5a_usize as *mut ControlBlock;
        (*block).__prev = 0xa5a5_a5a5_usize as *mut ControlBlock;
    }
    store_return(block, -1);
    store_error(block, number(aio::EINPROGRESS));

    let accepted = AcceptedFile {
        fd: -1,
        ofd: 3,
        status: 0,
        stream: false,
    };
    let job = new_job(
        block,
        &accepted,
        Request {
            op: OP_WRITE,
            buffer: ptr::null_mut(),
            nbytes: 0,
            offset: 0,
            event: Sigevent::ZERO,
        },
        ptr::null_mut(),
    );
    LIST_LOCK.acquire();
    link_job_locked(job);
    ready_push_locked(job);
    LIST_LOCK.release();

    let completion = detach_job(job, 4, 0);
    assert!(!linked(block), "the job is unlinked before publication");
    assert_eq!(
        load_error(block),
        number(aio::EINPROGRESS),
        "the caller still sees the request pending after unlink"
    );
    assert_eq!(load_return(block), -1);
    // SAFETY: `block` is still live and the engine no longer owns it.
    unsafe {
        assert_eq!((*block).__next, 0x5a5a_5a5a_usize as *mut ControlBlock);
        assert_eq!((*block).__prev, 0xa5a5_a5a5_usize as *mut ControlBlock);
    }

    publish(&completion);
    assert_eq!(load_error(block), 0);
    assert_eq!(load_return(block), 4);
    // SAFETY: the engine never links through the caller block.
    unsafe {
        assert_eq!((*block).__next, 0x5a5a_5a5a_usize as *mut ControlBlock);
        assert_eq!((*block).__prev, 0xa5a5_a5a5_usize as *mut ControlBlock);
    }
    // SAFETY: `block` came from `Box::into_raw` above and the engine no longer owns it.
    drop(unsafe { Box::from_raw(block) });
}
