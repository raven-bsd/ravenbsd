// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S965 POSIX message-queue conformance probe (test-only, Rust).
//!
//! Runs the `mqueue.h` lifecycle on the release image: name validation, `O_CREAT`/`O_EXCL`,
//! attribute defaults and limits, send/receive with priority order, full-queue `EAGAIN`,
//! absolute timeout `ETIMEDOUT`, `mq_unlink` lifetime, descriptor/error validation, and a
//! two-process producer/consumer pair over the shared queue object.
//!
//! The donor contract is FreeBSD `sys/kern/uipc_mqueue.c` (`kern_kmq_open`,
//! `mqueue_send`/`_mqueue_send`, `mqueue_receive`/`_mqueue_recv`, `kern_kmq_setattr`) and
//! POSIX `mq_open(2)`/`mq_send(2)`/`mq_receive(2)`; no donor expression is copied. The rows
//! assert the observable contract.
//!
//! Two controlled mutations encode what a broken implementation would believe and therefore
//! turn their rows red against the correct product:
//!   priority-lifo   -- the first receive is expected to return the lowest-priority message
//!   ignore-full     -- a send into a full non-blocking queue is expected to succeed

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int};
use core::sync::atomic::{AtomicUsize, Ordering};

#[path = "../harness/conformance.rs"]
mod conformance;

use conformance::State;

const TOPIC: &str = "posix-mq";

const O_WRONLY: c_int = 1;
const O_RDWR: c_int = 2;
const O_CREAT: c_int = 0x200;
const O_EXCL: c_int = 0x800;
const O_NONBLOCK: c_int = 0x4;

const EAGAIN: c_int = 35;
const EBADF: c_int = 9;
const EEXIST: c_int = 17;
const EINVAL: c_int = 22;
const EMSGSIZE: c_int = 40;
const ENOENT: c_int = 2;
const ETIMEDOUT: c_int = 60;

const CLOCK_REALTIME: c_int = 0;
const MQ_PRIO_MAX: u32 = 32;
const SIGUSR1: c_int = 30;
const SIGEV_NONE: c_int = 0;
const SIGEV_SIGNAL: c_int = 1;
const EBUSY: c_int = 16;

static NOTIFIED: AtomicUsize = AtomicUsize::new(0);

extern "C" fn on_usr1(_signal: c_int) {
    NOTIFIED.store(1, Ordering::Release);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MqAttr {
    mq_flags: i64,
    mq_maxmsg: i64,
    mq_msgsize: i64,
    mq_curmsgs: i64,
    reserved: [i64; 4],
}

impl MqAttr {
    const fn zero() -> Self {
        Self {
            mq_flags: 0,
            mq_maxmsg: 0,
            mq_msgsize: 0,
            mq_curmsgs: 0,
            reserved: [0; 4],
        }
    }

    const fn new(maxmsg: i64, msgsize: i64) -> Self {
        Self {
            mq_flags: 0,
            mq_maxmsg: maxmsg,
            mq_msgsize: msgsize,
            mq_curmsgs: 0,
            reserved: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

/// The 64-byte `struct sigevent`: one `sigval`, then `sigev_signo` and `sigev_notify` in the
/// second word, then reserved words.
#[repr(C)]
#[derive(Clone, Copy)]
struct Sigevent {
    value: u64,
    signo: c_int,
    notify: c_int,
    padding: [u64; 6],
}

impl Sigevent {
    const fn new(notify: c_int, signo: c_int, value: u64) -> Self {
        Self {
            value,
            signo,
            notify,
            padding: [0; 6],
        }
    }
}

unsafe extern "C" {
    fn mq_open(name: *const c_char, flags: c_int, mode: u32, attr: *const MqAttr) -> c_int;
    fn mq_close(mqd: c_int) -> c_int;
    fn mq_getattr(mqd: c_int, attr: *mut MqAttr) -> c_int;
    fn mq_setattr(mqd: c_int, attr: *const MqAttr, old: *mut MqAttr) -> c_int;
    fn mq_send(mqd: c_int, message: *const c_char, length: usize, priority: u32) -> c_int;
    fn mq_receive(mqd: c_int, message: *mut c_char, length: usize, priority: *mut u32) -> isize;
    fn mq_timedsend(
        mqd: c_int,
        message: *const c_char,
        length: usize,
        priority: u32,
        timeout: *const Timespec,
    ) -> c_int;
    fn mq_timedreceive(
        mqd: c_int,
        message: *mut c_char,
        length: usize,
        priority: *mut u32,
        timeout: *const Timespec,
    ) -> isize;
    fn mq_unlink(name: *const c_char) -> c_int;
    fn mq_notify(mqd: c_int, notification: *const Sigevent) -> c_int;
    fn signal(signal: c_int, handler: usize) -> usize;
    fn __errno_location() -> *mut c_int;
    fn clock_gettime(clock: c_int, time: *mut Timespec) -> c_int;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(code: c_int) -> !;
    fn nanosleep(request: *const Timespec, remaining: *mut Timespec) -> c_int;
}

fn errno() -> c_int {
    // SAFETY: the libc entry point returns this thread's errno cell.
    unsafe { *__errno_location() }
}

fn c_str_eq(pointer: *const c_char, literal: &[u8]) -> bool {
    let mut index = 0usize;
    loop {
        // SAFETY: callers pass NUL-terminated argv strings; the scan stops at the NUL.
        let byte = unsafe { *pointer.add(index) } as u8;
        if index == literal.len() {
            return byte == 0;
        }
        if byte != literal[index] {
            return false;
        }
        index += 1;
    }
}

fn now() -> Timespec {
    let mut value = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `value` is a live writable record.
    unsafe {
        clock_gettime(CLOCK_REALTIME, &mut value);
    }
    value
}

fn after(milliseconds: i64) -> Timespec {
    let mut value = now();
    value.tv_nsec += milliseconds * 1_000_000;
    while value.tv_nsec >= 1_000_000_000 {
        value.tv_sec += 1;
        value.tv_nsec -= 1_000_000_000;
    }
    value
}

fn elapsed_ms(start: &Timespec) -> i64 {
    let end = now();
    (end.tv_sec - start.tv_sec) * 1_000
        + (end.tv_nsec - start.tv_nsec) / 1_000_000
}

const NAME_CREATE: &[u8] = b"/s965mq-create\0";
const NAME_DEFAULT: &[u8] = b"/s965mq-default\0";
const NAME_EXCL: &[u8] = b"/s965mq-excl\0";
const NAME_MISSING: &[u8] = b"/s965mq-missing\0";
const NAME_PRIORITY: &[u8] = b"/s965mq-priority\0";
const NAME_FULL: &[u8] = b"/s965mq-full\0";
const NAME_TIMEOUT: &[u8] = b"/s965mq-timeout\0";
const NAME_UNLINK: &[u8] = b"/s965mq-unlink\0";
const NAME_PROCESS: &[u8] = b"/s965mq-process\0";
const NAME_SAME: &[u8] = b"/s977mq-same\0";
const NAME_NOTIFY: &[u8] = b"/s977mq-notify\0";
const NAME_MUT_PRIORITY: &[u8] = b"/s965mq-mut-priority\0";
const NAME_MUT_FULL: &[u8] = b"/s965mq-mut-full\0";

fn name(pointer: &[u8]) -> *const c_char {
    pointer.as_ptr().cast::<c_char>()
}

fn open_create(pointer: &[u8], maxmsg: i64, msgsize: i64) -> c_int {
    let attr = MqAttr::new(maxmsg, msgsize);
    // SAFETY: `pointer` is a NUL-terminated name; `attr` is live for the call.
    unsafe { mq_open(name(pointer), O_CREAT | O_RDWR, 0o600, &attr) }
}

fn open_flags(pointer: &[u8], flags: c_int) -> c_int {
    // SAFETY: `pointer` is a NUL-terminated name.
    unsafe { mq_open(name(pointer), flags, 0, core::ptr::null()) }
}

fn expect_open(pointer: &[u8], maxmsg: i64, msgsize: i64) -> Option<c_int> {
    let mqd = open_create(pointer, maxmsg, msgsize);
    if mqd < 0 { None } else { Some(mqd) }
}

fn close(mqd: c_int) {
    if mqd >= 0 {
        // SAFETY: `mqd` came from `mq_open`.
        unsafe {
            mq_close(mqd);
        }
    }
}

fn unlink_name(pointer: &[u8]) -> c_int {
    // SAFETY: `pointer` is a NUL-terminated name.
    unsafe { mq_unlink(name(pointer)) }
}

fn reset(pointer: &[u8]) {
    let _ = unlink_name(pointer);
}

fn send_text(mqd: c_int, text: &[u8], priority: u32) -> c_int {
    // SAFETY: `text` is a live readable buffer.
    unsafe { mq_send(mqd, text.as_ptr().cast::<c_char>(), text.len(), priority) }
}

fn receive_text(mqd: c_int, buffer: &mut [u8], priority: &mut u32) -> isize {
    // SAFETY: `buffer` is live and writable; `priority` is a live writable word.
    unsafe {
        mq_receive(
            mqd,
            buffer.as_mut_ptr().cast::<c_char>(),
            buffer.len(),
            priority,
        )
    }
}

fn same_message(stored: &[u8], expected: &[u8]) -> bool {
    stored == expected
}

fn prepare(pointer: &[u8], maxmsg: i64, msgsize: i64) -> Option<c_int> {
    reset(pointer);
    expect_open(pointer, maxmsg, msgsize)
}

fn row_lifecycle(state: &mut State, pointer: &[u8]) {
    reset(pointer);
    let mqd = open_create(pointer, 4, 64);
    let mut attr = MqAttr::zero();
    let created = mqd >= 0;
    let getattr = if created {
        // SAFETY: `attr` is a live writable record.
        unsafe { mq_getattr(mqd, &mut attr) }
    } else {
        -1
    };
    let mut buffer = [0u8; 64];
    let sent = if created {
        send_text(mqd, b"hello", 7)
    } else {
        -1
    };
    let mut priority = 0u32;
    let received = if created {
        receive_text(mqd, &mut buffer, &mut priority)
    } else {
        -1
    };
    state.check(
        "open-create",
        created
            && getattr == 0
            && attr.mq_maxmsg == 4
            && attr.mq_msgsize == 64
            && attr.mq_curmsgs == 0
            && sent == 0
            && received == 5
            && priority == 7
            && same_message(&buffer[..5], b"hello"),
        format_args!(
            "created={} getattr={} maxmsg={} msgsize={} cur={} sent={} received={} prio={}",
            created,
            getattr,
            attr.mq_maxmsg,
            attr.mq_msgsize,
            attr.mq_curmsgs,
            sent,
            received,
            priority
        ),
    );
    close(mqd);
    let _ = unlink_name(pointer);
}

fn row_defaults(state: &mut State, pointer: &[u8]) {
    reset(pointer);
    // SAFETY: `pointer` is a NUL-terminated name; no creation attribute is supplied.
    let mqd = unsafe { mq_open(name(pointer), O_CREAT | O_RDWR, 0o600, core::ptr::null()) };
    let mut attr = MqAttr::zero();
    let getattr = if mqd >= 0 {
        // SAFETY: `attr` is a live writable record.
        unsafe { mq_getattr(mqd, &mut attr) }
    } else {
        -1
    };
    state.check(
        "attr-defaults",
        mqd >= 0 && getattr == 0 && attr.mq_maxmsg == 10 && attr.mq_msgsize == 1024,
        format_args!(
            "mqd={} getattr={} maxmsg={} msgsize={}",
            mqd, getattr, attr.mq_maxmsg, attr.mq_msgsize
        ),
    );
    close(mqd);
    let _ = unlink_name(pointer);
}

fn row_open_excl(state: &mut State, pointer: &[u8]) {
    reset(pointer);
    let first = open_create(pointer, 2, 32);
    // `O_CREAT` without `O_EXCL` opens the existing queue, as the donor does.
    let second = if first >= 0 {
        open_create(pointer, 2, 32)
    } else {
        -1
    };
    let existing = if first >= 0 {
        open_flags(pointer, O_RDWR)
    } else {
        -1
    };
    let third = if first >= 0 {
        // SAFETY: `pointer` is a NUL-terminated name.
        unsafe { mq_open(name(pointer), O_CREAT | O_EXCL | O_RDWR, 0o600, core::ptr::null()) }
    } else {
        -1
    };
    let excl_errno = if third < 0 { errno() } else { 0 };
    state.check(
        "open-excl",
        first >= 0 && second >= 0 && existing >= 0 && third < 0 && excl_errno == EEXIST,
        format_args!(
            "first={} second={} existing={} third={} excl_errno={}",
            first, second, existing, third, excl_errno
        ),
    );
    close(first);
    close(second);
    close(existing);
    let _ = unlink_name(pointer);
}

fn row_open_missing(state: &mut State, pointer: &[u8]) {
    reset(pointer);
    let missing = open_flags(pointer, O_RDWR);
    let missing_errno = errno();
    state.check(
        "open-missing",
        missing < 0 && missing_errno == ENOENT,
        format_args!("missing={} errno={}", missing, missing_errno),
    );
}

fn row_name_invalid(state: &mut State) {
    // SAFETY: each literal is a NUL-terminated name.
    let no_slash = unsafe { mq_open(b"no-slash\0".as_ptr().cast::<c_char>(), O_RDWR, 0, core::ptr::null()) };
    let no_slash_errno = errno();
    // SAFETY: each literal is a NUL-terminated name.
    let slash = unsafe { mq_open(b"/a/b\0".as_ptr().cast::<c_char>(), O_RDWR, 0, core::ptr::null()) };
    let slash_errno = errno();
    // SAFETY: each literal is a NUL-terminated name.
    let dot = unsafe { mq_unlink(b"/.\0".as_ptr().cast::<c_char>()) };
    let dot_errno = errno();
    state.check(
        "name-invalid",
        no_slash < 0 && no_slash_errno == EINVAL && slash < 0 && slash_errno == EINVAL && dot < 0
            && dot_errno == EINVAL,
        format_args!(
            "no_slash={}/{} slash={}/{} dot={}/{}",
            no_slash, no_slash_errno, slash, slash_errno, dot, dot_errno
        ),
    );
}

fn row_attr_limits(state: &mut State) {
    let mut errors = [0i32; 4];
    for (index, (maxmsg, msgsize)) in [(0i64, 64i64), (101, 64), (4, 0), (4, 16385)]
        .iter()
        .enumerate()
    {
        reset(NAME_CREATE);
        let _ = open_create(NAME_CREATE, *maxmsg, *msgsize);
        errors[index] = errno();
        let _ = unlink_name(NAME_CREATE);
    }
    state.check(
        "attr-limits",
        errors.iter().all(|value| *value == EINVAL),
        format_args!(
            "zero_max={} big_max={} zero_size={} big_size={}",
            errors[0], errors[1], errors[2], errors[3]
        ),
    );
}

fn row_size_and_priority_limits(state: &mut State, pointer: &[u8]) {
    let Some(mqd) = prepare(pointer, 2, 8) else {
        state.check("msgsize", false, format_args!("open failed errno={}", errno()));
        return;
    };
    let mut priority = 0u32;
    let mut buffer = [0u8; 16];
    let too_big = send_text(mqd, b"123456789", 0);
    let too_big_errno = errno();
    let bad_prio = send_text(mqd, b"x", MQ_PRIO_MAX);
    let bad_prio_errno = errno();
    let short_buffer = receive_text(mqd, &mut buffer[..7], &mut priority);
    let short_errno = errno();
    state.check(
        "msgsize",
        too_big < 0
            && too_big_errno == EMSGSIZE
            && bad_prio < 0
            && bad_prio_errno == EINVAL
            && short_buffer < 0
            && short_errno == EMSGSIZE,
        format_args!(
            "too_big={}/{} bad_prio={}/{} short={}/{}",
            too_big, too_big_errno, bad_prio, bad_prio_errno, short_buffer, short_errno
        ),
    );
    close(mqd);
    let _ = unlink_name(pointer);
}

fn row_priority(state: &mut State, pointer: &[u8], lifo: bool) {
    let Some(mqd) = prepare(pointer, 4, 32) else {
        state.check("priority-order", false, format_args!("open failed errno={}", errno()));
        return;
    };
    let sent = send_text(mqd, b"low", 1)
        | send_text(mqd, b"high-1", 30)
        | send_text(mqd, b"mid", 10)
        | send_text(mqd, b"high-2", 30);
    let mut first = [0u8; 32];
    let mut second = [0u8; 32];
    let mut third = [0u8; 32];
    let mut fourth = [0u8; 32];
    let mut p1 = 0u32;
    let mut p2 = 0u32;
    let mut p3 = 0u32;
    let mut p4 = 0u32;
    let r1 = receive_text(mqd, &mut first, &mut p1);
    let r2 = receive_text(mqd, &mut second, &mut p2);
    let r3 = receive_text(mqd, &mut third, &mut p3);
    let r4 = receive_text(mqd, &mut fourth, &mut p4);
    let ordered = !lifo;
    let pass = if ordered {
        sent == 0
            && r1 == 6
            && p1 == 30
            && same_message(&first[..6], b"high-1")
            && r2 == 6
            && p2 == 30
            && same_message(&second[..6], b"high-2")
            && r3 == 3
            && p3 == 10
            && same_message(&third[..3], b"mid")
            && r4 == 3
            && p4 == 1
            && same_message(&fourth[..3], b"low")
    } else {
        // The controlled mutation expects the lowest priority first, which the correct
        // product rejects.
        r1 == 3 && p1 == 1 && same_message(&first[..3], b"low")
    };
    state.check(
        "priority-order",
        pass,
        format_args!(
            "sent={} r={}/{}, {}/{}, {}/{}, {}/{} first={:?}",
            sent, r1, p1, r2, p2, r3, p3, r4, p4, &first[..3]
        ),
    );
    close(mqd);
    let _ = unlink_name(pointer);
}

fn row_full(state: &mut State, pointer: &[u8], ignore_full: bool) {
    let Some(mqd) = prepare(pointer, 2, 16) else {
        state.check("full-queue", false, format_args!("open failed errno={}", errno()));
        return;
    };
    // The descriptor is created non-blocking for this row.
    let mut attr = MqAttr::zero();
    attr.mq_flags = i64::from(O_NONBLOCK);
    // SAFETY: `attr` is a live readable record; `old` is null.
    let setattr = unsafe { mq_setattr(mqd, &attr, core::ptr::null_mut()) };
    let first = send_text(mqd, b"one", 1);
    let second = send_text(mqd, b"two", 2);
    let third = send_text(mqd, b"three", 3);
    let third_errno = errno();
    let mut current = MqAttr::zero();
    // SAFETY: `current` is a live writable record.
    let getattr = unsafe { mq_getattr(mqd, &mut current) };
    let mut buffer = [0u8; 16];
    let mut priority = 0u32;
    let received = receive_text(mqd, &mut buffer, &mut priority);
    let fourth = send_text(mqd, b"four", 4);
    let pass = if ignore_full {
        // The controlled mutation expects the full queue to accept the third message.
        third == 0
    } else {
        setattr == 0
            && first == 0
            && second == 0
            && third < 0
            && third_errno == EAGAIN
            && getattr == 0
            && current.mq_curmsgs == 2
            && received == 3
            && priority == 2
            && fourth == 0
    };
    state.check(
        "full-queue",
        pass,
        format_args!(
            "setattr={} first={} second={} third={}/{} cur={} received={}/{} fourth={}",
            setattr,
            first,
            second,
            third,
            third_errno,
            current.mq_curmsgs,
            received,
            priority,
            fourth
        ),
    );
    close(mqd);
    let _ = unlink_name(pointer);
}

fn row_timeout(state: &mut State, pointer: &[u8]) {
    let Some(mqd) = prepare(pointer, 1, 16) else {
        state.check("timeout", false, format_args!("open failed errno={}", errno()));
        return;
    };
    let mut buffer = [0u8; 16];
    let mut priority = 0u32;
    let start = now();
    let deadline = after(100);
    // SAFETY: the buffer and priority are live; the deadline is a live absolute record.
    let received = unsafe {
        mq_timedreceive(
            mqd,
            buffer.as_mut_ptr().cast::<c_char>(),
            buffer.len(),
            &mut priority,
            &deadline,
        )
    };
    let timed_errno = errno();
    let waited = elapsed_ms(&start);
    state.check(
        "timeout",
        received < 0 && timed_errno == ETIMEDOUT && waited >= 80,
        format_args!(
            "received={} errno={} waited_ms={}",
            received, timed_errno, waited
        ),
    );
    close(mqd);
    let _ = unlink_name(pointer);
}

fn row_unlink(state: &mut State, pointer: &[u8]) {
    let Some(mqd) = prepare(pointer, 2, 16) else {
        state.check("unlink", false, format_args!("open failed errno={}", errno()));
        return;
    };
    let removed = unlink_name(pointer);
    let reopen = open_flags(pointer, O_RDWR);
    let reopen_errno = errno();
    let again = unlink_name(pointer);
    let again_errno = errno();
    let still_works = send_text(mqd, b"live", 0);
    let mut buffer = [0u8; 16];
    let mut priority = 0u32;
    let received = receive_text(mqd, &mut buffer, &mut priority);
    state.check(
        "unlink",
        removed == 0
            && reopen < 0
            && reopen_errno == ENOENT
            && again < 0
            && again_errno == ENOENT
            && still_works == 0
            && received == 4,
        format_args!(
            "removed={} reopen={}/{} again={}/{} send={} received={}",
            removed, reopen, reopen_errno, again, again_errno, still_works, received
        ),
    );
    close(mqd);
}

fn row_bad_descriptor(state: &mut State) {
    let mut attr = MqAttr::zero();
    // SAFETY: scalar argument; `attr` is a live writable record.
    let getattr = unsafe { mq_getattr(9999, &mut attr) };
    let getattr_errno = errno();
    let sent = send_text(9999, b"x", 0);
    let sent_errno = errno();
    // SAFETY: scalar argument.
    let closed = unsafe { mq_close(9999) };
    let closed_errno = errno();
    state.check(
        "bad-descriptor",
        getattr < 0
            && getattr_errno == EBADF
            && sent < 0
            && sent_errno == EBADF
            && closed < 0
            && closed_errno == EBADF,
        format_args!(
            "getattr={}/{} send={}/{} close={}/{}",
            getattr, getattr_errno, sent, sent_errno, closed, closed_errno
        ),
    );
}

fn row_two_process(state: &mut State, pointer: &[u8]) {
    let Some(mqd) = prepare(pointer, 2, 32) else {
        state.check("two-process", false, format_args!("open failed errno={}", errno()));
        return;
    };
    // SAFETY: fork takes no arguments and the child only calls async-signal-safe libc calls
    // before `_exit`.
    let child = unsafe { fork() };
    if child == 0 {
        let delay = Timespec {
            tv_sec: 0,
            tv_nsec: 100_000_000,
        };
        // SAFETY: `delay` is a live readable record; no remainder is requested.
        unsafe {
            nanosleep(&delay, core::ptr::null_mut());
        }
        let child_queue = open_flags(pointer, O_WRONLY);
        if child_queue >= 0 {
            let _ = send_text(child_queue, b"child", 9);
            // SAFETY: `child_queue` came from `mq_open`.
            unsafe {
                mq_close(child_queue);
            }
        }
        // SAFETY: the child must not run the parent's atexit handlers or test rows.
        unsafe { _exit(0) };
    }
    let start = now();
    let deadline = after(2_000);
    let mut buffer = [0u8; 32];
    let mut priority = 0u32;
    // SAFETY: the buffer and priority are live; the deadline is a live absolute record.
    let received = unsafe {
        mq_timedreceive(
            mqd,
            buffer.as_mut_ptr().cast::<c_char>(),
            buffer.len(),
            &mut priority,
            &deadline,
        )
    };
    let received_errno = errno();
    let waited = elapsed_ms(&start);
    let mut status = 0;
    let waited_child = if child > 0 {
        // SAFETY: `status` is a live writable word.
        unsafe { waitpid(child, &mut status, 0) }
    } else {
        -1
    };
    state.check(
        "two-process",
        child > 0
            && received == 5
            && same_message(&buffer[..5], b"child")
            && priority == 9
            && waited >= 50
            && waited_child == child
            && status == 0,
        format_args!(
            "child={} received={}/{} errno={} prio={} waited_ms={} waited_child={} status={}",
            child,
            received,
            priority,
            received_errno,
            priority,
            waited,
            waited_child,
            status
        ),
    );
    close(mqd);
    let _ = unlink_name(pointer);
}

fn row_same_process(state: &mut State, pointer: &[u8]) {
    let Some(first) = prepare(pointer, 2, 16) else {
        state.check(
            "same-process-opens",
            false,
            format_args!("open failed errno={}", errno()),
        );
        return;
    };
    let second = open_flags(pointer, O_RDWR);
    let sent = send_text(first, b"same", 6);
    let mut attr = MqAttr::zero();
    let getattr = if second >= 0 {
        // SAFETY: `attr` is a live writable record.
        unsafe { mq_getattr(second, &mut attr) }
    } else {
        -1
    };
    let mut buffer = [0u8; 16];
    let mut priority = 0u32;
    let received = if second >= 0 {
        receive_text(second, &mut buffer, &mut priority)
    } else {
        -1
    };
    state.check(
        "same-process-opens",
        first >= 0
            && second >= 0
            && sent == 0
            && getattr == 0
            && attr.mq_curmsgs == 1
            && received == 4
            && priority == 6
            && same_message(&buffer[..4], b"same"),
        format_args!(
            "first={} second={} sent={} getattr={} cur={} received={}/{}",
            first, second, sent, getattr, attr.mq_curmsgs, received, priority
        ),
    );
    close(second);
    close(first);
    let _ = unlink_name(pointer);
}

fn row_notify(state: &mut State, pointer: &[u8]) {
    let Some(mqd) = prepare(pointer, 2, 16) else {
        state.check("notify", false, format_args!("open failed errno={}", errno()));
        return;
    };
    NOTIFIED.store(0, Ordering::Release);
    // SAFETY: the handler has the C `signal` signature; the probe restores the old one below.
    let old = unsafe { signal(SIGUSR1, on_usr1 as *const () as usize) };
    let event = Sigevent::new(SIGEV_SIGNAL, SIGUSR1, 0x51);
    // SAFETY: `event` is a live readable record.
    let registered = unsafe { mq_notify(mqd, &event) };
    // A second registration while this one is active is EBUSY.
    // SAFETY: `event` is a live readable record.
    let second = unsafe { mq_notify(mqd, &event) };
    let second_errno = if second < 0 { errno() } else { 0 };
    let sent = send_text(mqd, b"note", 4);
    let mut waited = 0usize;
    while NOTIFIED.load(Ordering::Acquire) == 0 && waited < 200 {
        let delay = Timespec {
            tv_sec: 0,
            tv_nsec: 5_000_000,
        };
        // SAFETY: `delay` is a live readable record; no remainder is requested.
        unsafe {
            nanosleep(&delay, core::ptr::null_mut());
        }
        waited += 1;
    }
    let delivered = NOTIFIED.load(Ordering::Acquire);
    let mut buffer = [0u8; 16];
    let mut priority = 0u32;
    let _ = receive_text(mqd, &mut buffer, &mut priority);
    NOTIFIED.store(0, Ordering::Release);
    // `SIGEV_NONE` consumes a registration without a signal.
    let none = Sigevent::new(SIGEV_NONE, 0, 0);
    // SAFETY: `none` is a live readable record.
    let registered_none = unsafe { mq_notify(mqd, &none) };
    let sent_none = send_text(mqd, b"none", 4);
    let none_delay = Timespec {
        tv_sec: 0,
        tv_nsec: 20_000_000,
    };
    // SAFETY: `none_delay` is a live readable record; no remainder is requested.
    unsafe {
        nanosleep(&none_delay, core::ptr::null_mut());
    }
    let none_delivered = NOTIFIED.load(Ordering::Acquire);
    let _ = receive_text(mqd, &mut buffer, &mut priority);
    // SAFETY: a null notification deregisters; `old` restores the previous disposition.
    unsafe {
        let _ = mq_notify(mqd, core::ptr::null());
        let _ = signal(SIGUSR1, old);
    }
    state.check(
        "notify",
        registered == 0
            && second < 0
            && second_errno == EBUSY
            && sent == 0
            && delivered == 1
            && registered_none == 0
            && sent_none == 0
            && none_delivered == 0,
        format_args!(
            "registered={} second={}/{} sent={} delivered={} none_reg={} none_sent={} none_delivered={}",
            registered,
            second,
            second_errno,
            sent,
            delivered,
            registered_none,
            sent_none,
            none_delivered
        ),
    );
    close(mqd);
    let _ = unlink_name(pointer);
}

fn step(name: &str) {
    conformance::emit(format_args!("CONFORM {TOPIC} step={name}\n"));
}

fn run_normal() -> i32 {
    let mut state = State::begin(TOPIC);
    step("open-create");
    row_lifecycle(&mut state, NAME_CREATE);
    step("attr-defaults");
    row_defaults(&mut state, NAME_DEFAULT);
    step("open-excl");
    row_open_excl(&mut state, NAME_EXCL);
    step("open-missing");
    row_open_missing(&mut state, NAME_MISSING);
    step("name-invalid");
    row_name_invalid(&mut state);
    step("attr-limits");
    row_attr_limits(&mut state);
    step("msgsize");
    row_size_and_priority_limits(&mut state, NAME_CREATE);
    step("priority-order");
    row_priority(&mut state, NAME_PRIORITY, false);
    step("full-queue");
    row_full(&mut state, NAME_FULL, false);
    step("timeout");
    row_timeout(&mut state, NAME_TIMEOUT);
    step("unlink");
    row_unlink(&mut state, NAME_UNLINK);
    step("bad-descriptor");
    row_bad_descriptor(&mut state);
    step("two-process");
    row_two_process(&mut state, NAME_PROCESS);
    step("same-process-opens");
    row_same_process(&mut state, NAME_SAME);
    step("notify");
    row_notify(&mut state, NAME_NOTIFY);
    state.finish()
}

fn run_mutation(mutation: &str) -> i32 {
    let mut state = State {
        topic: TOPIC,
        total: 0,
        passed: 0,
        failed: 0,
    };
    conformance::mutation_begin(TOPIC, mutation);
    match mutation {
        "priority-lifo" => row_priority(&mut state, NAME_MUT_PRIORITY, true),
        "ignore-full" => row_full(&mut state, NAME_MUT_FULL, true),
        _ => state.check(mutation, false, format_args!("unknown mutation")),
    }
    conformance::mutation_end(&state, mutation)
}

#[unsafe(no_mangle)]
pub extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    let mut failures = run_normal();
    let mut index = 1;
    while index < argc {
        // SAFETY: `index` is inside `argc` and argv carries that many pointers.
        let argument = unsafe { *argv.add(index as usize) };
        if !argument.is_null() && c_str_eq(argument, b"--all") {
            failures |= run_mutation("priority-lifo");
            failures |= run_mutation("ignore-full");
        }
        index += 1;
    }
    if failures == 0 { 0 } else { 1 }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    conformance::emit(format_args!("CONFORM {TOPIC} panic\n"));
    loop {
        core::hint::spin_loop();
    }
}
