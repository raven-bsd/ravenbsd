// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S966 POSIX AIO conformance probe (test-only, Rust).
//!
//! Exercises the control-block lifecycle over the real file and event primitives: submit,
//! `EINPROGRESS`, completion, `aio_return`, cancellation, suspend with a timeout, `fsync` and
//! two independent processes. The row contract and the controlled mutation are parsed by the
//! shared host runner.
//!
//! The donor contract is FreeBSD sys/kern/vfs_aio.c (`aio_aqueue`, `sys_aio_cancel`,
//! `kern_aio_suspend`) and musl src/aio/aio.c (worker completion and futex wake). No donor
//! expression is copied; the rows assert observable errors, return values and bytes.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_void};
use core::fmt::{self, Write};

const TOPIC: &str = "posix-aio";

/// One serial line, built on the stack.
const LINE: usize = 1024;

struct Buffer {
    data: [u8; LINE],
    len: usize,
}

impl Buffer {
    const fn new() -> Self {
        Self {
            data: [0; LINE],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

impl fmt::Write for Buffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let bytes = text.as_bytes();
        if self.len + bytes.len() > self.data.len() {
            return Err(fmt::Error);
        }
        self.data[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

/// Write one line to the kernel debug console (the serial console).
///
/// The service's stdout is attached after the console daemon; the debug console is available
/// from the first user instruction, so the row contract cannot be lost to a startup race.
fn emit(arguments: fmt::Arguments<'_>) {
    let mut buffer = Buffer::new();
    let _ = buffer.write_fmt(arguments);
    let bytes = buffer.as_bytes();
    let number = 0x03usize;
    let _result: isize;
    // SAFETY: DEBUG_WRITE reads `bytes.len()` bytes from the valid stack slice; the syscall
    // number and the register convention are the raven-abi contract.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") number as isize => _result,
            in("rdi") bytes.as_ptr() as usize,
            in("rsi") bytes.len(),
            clobber_abi("C"),
            options(nostack),
        );
    }
}

/// Row bookkeeping for this topic.
struct State {
    topic: &'static str,
    total: u32,
    passed: u32,
    failed: u32,
}

impl State {
    fn begin(topic: &'static str) -> Self {
        emit(format_args!("CONFORM {topic} begin\n"));
        Self {
            topic,
            total: 0,
            passed: 0,
            failed: 0,
        }
    }

    fn check(&mut self, name: &str, pass: bool, detail: fmt::Arguments<'_>) {
        self.total += 1;
        if pass {
            self.passed += 1;
        } else {
            self.failed += 1;
        }
        let status = if pass { "PASS" } else { "FAIL" };
        emit(format_args!(
            "CONFORM {} row={} status={} detail={}\n",
            self.topic, name, status, detail
        ));
    }

    fn finish(self) -> c_int {
        emit(format_args!(
            "CONFORM {} summary passed={} total={} failures={}\n",
            self.topic, self.passed, self.total, self.failed
        ));
        emit(format_args!(
            "CONFORM {} done failures={}\n",
            self.topic, self.failed
        ));
        if self.failed == 0 { 0 } else { 1 }
    }
}

fn mutation_begin(topic: &str, mutation: &str) {
    emit(format_args!(
        "CONFORM-MUTATION topic={topic} begin={mutation}\n"
    ));
}

fn mutation_end(state: &State, mutation: &str) -> c_int {
    emit(format_args!(
        "CONFORM-MUTATION topic={} end={} failures={}\n",
        state.topic, mutation, state.failed
    ));
    if state.failed == 0 { 0 } else { 1 }
}

const EAGAIN: c_int = 35;
const EBADF: c_int = 9;
const ECANCELED: c_int = 85;
const EFAULT: c_int = 14;
const EINPROGRESS: c_int = 36;
const EINVAL: c_int = 22;
const ENOSYS: c_int = 78;

const AIO_CANCELED: c_int = 0;
const AIO_NOTCANCELED: c_int = 1;
const AIO_ALLDONE: c_int = 2;

const LIO_WAIT: c_int = 0;
const LIO_READ: c_int = 0;
const LIO_WRITE: c_int = 1;

const O_RDWR: c_int = 2;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;
const O_SYNC: c_int = 0x80;
const O_DSYNC: c_int = 0x1000000;
const SIGEV_THREAD: i32 = 2;

const BLOCK: usize = 8192;

#[repr(C)]
#[derive(Clone, Copy)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

const WAIT: Timespec = Timespec {
    tv_sec: 5,
    tv_nsec: 0,
};

/// The public 168-byte `struct aiocb`.
#[repr(C)]
struct Aiocb {
    fildes: c_int,
    lio_opcode: c_int,
    reqprio: c_int,
    _pad0: c_int,
    buf: *mut c_void,
    nbytes: usize,
    sigevent: [u64; 8],
    td: usize,
    lock: [c_int; 2],
    err: c_int,
    _pad1: c_int,
    ret: isize,
    offset: i64,
    next: usize,
    prev: usize,
    dummy: [u8; 16],
}

const _: () = assert!(core::mem::size_of::<Aiocb>() == 168);

impl Aiocb {
    const fn zeroed() -> Self {
        Self {
            fildes: 0,
            lio_opcode: 0,
            reqprio: 0,
            _pad0: 0,
            buf: core::ptr::null_mut(),
            nbytes: 0,
            sigevent: [0; 8],
            td: 0,
            lock: [0; 2],
            err: 0,
            _pad1: 0,
            ret: 0,
            offset: 0,
            next: 0,
            prev: 0,
            dummy: [0; 16],
        }
    }

    fn error(&self) -> c_int {
        // SAFETY: the libc writes `__err` through the block pointer; read it fresh.
        unsafe { core::ptr::read_volatile(core::ptr::addr_of!(self.err)) }
    }

    fn value(&self) -> isize {
        // SAFETY: the libc writes `__ret` through the block pointer; read it fresh.
        unsafe { core::ptr::read_volatile(core::ptr::addr_of!(self.ret)) }
    }

    fn notify_thread(&mut self) {
        self.sigevent[1] = (self.sigevent[1] & 0xffff_ffff) | ((SIGEV_THREAD as u64) << 32);
    }
}

unsafe extern "C" {
    fn aio_read(block: *mut c_void) -> c_int;
    fn aio_write(block: *mut c_void) -> c_int;
    fn aio_error(block: *const c_void) -> c_int;
    fn aio_return(block: *mut c_void) -> isize;
    fn aio_cancel(fd: c_int, block: *mut c_void) -> c_int;
    fn aio_suspend(list: *const *const c_void, count: c_int, timeout: *const Timespec) -> c_int;
    fn aio_fsync(operation: c_int, block: *mut c_void) -> c_int;
    fn lio_listio(
        mode: c_int,
        list: *const *mut c_void,
        count: c_int,
        event: *mut c_void,
    ) -> c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
    fn pread(fd: c_int, buffer: *mut c_void, count: usize, offset: i64) -> isize;
    fn write(fd: c_int, buffer: *const c_void, count: usize) -> isize;
    fn pipe(fds: *mut c_int) -> c_int;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn getpid() -> c_int;
    fn _exit(status: c_int) -> !;
    fn __errno_location() -> *mut c_int;
}

fn errno() -> c_int {
    // SAFETY: the libc entry point returns this thread's errno slot.
    unsafe { *__errno_location() }
}

fn set_errno(value: c_int) {
    // SAFETY: the libc entry point returns this thread's errno slot.
    unsafe { *__errno_location() = value };
}

struct Text<const N: usize> {
    data: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    const fn new() -> Self {
        Self {
            data: [0; N],
            len: 0,
        }
    }

    fn as_ptr(&self) -> *const c_char {
        self.data.as_ptr() as *const c_char
    }
}

impl<const N: usize> Write for Text<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let bytes = text.as_bytes();
        if self.len + bytes.len() > self.data.len() {
            return Err(fmt::Error);
        }
        self.data[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

fn path_for(suffix: &str) -> Text<128> {
    let mut text = Text::new();
    // SAFETY: getpid has no preconditions.
    let _ = write!(
        &mut text,
        "/tmp/posix-aio-{}-{}\0",
        unsafe { getpid() },
        suffix
    );
    text
}

fn create_file(suffix: &str) -> (c_int, Text<128>) {
    let path = path_for(suffix);
    // SAFETY: the path is NUL-terminated and the mode is supplied for O_CREAT.
    let fd = unsafe { open(path.as_ptr(), O_RDWR | O_CREAT | O_TRUNC, 0o600 as c_int) };
    (fd, path)
}

fn fill(buffer: &mut [u8], seed: u8) {
    let mut index = 0usize;
    while index < buffer.len() {
        buffer[index] = seed.wrapping_add(index as u8);
        index += 1;
    }
}

fn wait(block: &Aiocb) -> (c_int, isize) {
    let list = [block as *const Aiocb as *const c_void];
    loop {
        // SAFETY: `block` is a live aiocb owned by this frame.
        let error = unsafe { aio_error(block as *const Aiocb as *const c_void) };
        if error != EINPROGRESS {
            // SAFETY: the block is live and complete.
            let value = unsafe { aio_return(block as *const Aiocb as *mut c_void) };
            return (error, value);
        }
        // SAFETY: the one-element list and the timeout are readable for the call.
        let result = unsafe { aio_suspend(list.as_ptr(), 1, &WAIT) };
        if result != 0 {
            // SAFETY: the block is live; report the current state even on a timeout.
            return (
                unsafe { aio_error(block as *const Aiocb as *const c_void) },
                unsafe { aio_return(block as *const Aiocb as *mut c_void) },
            );
        }
    }
}

fn read_back(fd: c_int, buffer: &mut [u8], offset: i64) -> isize {
    // SAFETY: the buffer is writable for its length and the descriptor is ours.
    unsafe { pread(fd, buffer.as_mut_ptr().cast::<c_void>(), buffer.len(), offset) }
}

fn close_and_unlink(fd: c_int, path: &Text<128>) {
    // SAFETY: the descriptor and path are owned by this row.
    unsafe {
        close(fd);
        unlink(path.as_ptr());
    }
}

fn row_write_read_back(state: &mut State) {
    let (fd, path) = create_file("wr");
    if fd < 0 {
        state.check(
            "write-read-back",
            false,
            format_args!("open_errno={}", errno()),
        );
        return;
    }
    let mut write_buffer = [0u8; BLOCK];
    let mut read_buffer = [0u8; BLOCK];
    fill(&mut write_buffer, 0xa0);

    let mut write_block = Aiocb::zeroed();
    write_block.fildes = fd;
    write_block.buf = write_buffer.as_mut_ptr().cast::<c_void>();
    write_block.nbytes = BLOCK;
    write_block.offset = 0;
    // SAFETY: the block and buffer stay live through the completion wait.
    let submitted = unsafe { aio_write((&mut write_block as *mut Aiocb).cast::<c_void>()) };
    let (write_error, write_return) = if submitted == 0 {
        wait(&write_block)
    } else {
        (errno(), -1)
    };

    let mut read_block = Aiocb::zeroed();
    read_block.fildes = fd;
    read_block.buf = read_buffer.as_mut_ptr().cast::<c_void>();
    read_block.nbytes = BLOCK;
    read_block.offset = 0;
    // SAFETY: the block and buffer stay live through the completion wait.
    let read_submitted = unsafe { aio_read((&mut read_block as *mut Aiocb).cast::<c_void>()) };
    let (read_error, read_return) = if read_submitted == 0 {
        wait(&read_block)
    } else {
        (errno(), -1)
    };

    let same = write_buffer == read_buffer;
    state.check(
        "write-read-back",
        submitted == 0
            && write_error == 0
            && write_return == BLOCK as isize
            && read_submitted == 0
            && read_error == 0
            && read_return == BLOCK as isize
            && same,
        format_args!(
            "submit={}/{} write={}/{} read_submit={} read={}/{} same={}",
            submitted,
            errno(),
            write_error,
            write_return,
            read_submitted,
            read_error,
            read_return,
            same
        ),
    );
    close_and_unlink(fd, &path);
}

fn row_completion_order(state: &mut State) {
    let (fd, path) = create_file("order");
    if fd < 0 {
        state.check(
            "completion-order",
            false,
            format_args!("open_errno={}", errno()),
        );
        return;
    }
    let mut first = [0u8; 4096];
    let mut second = [0u8; 4096];
    fill(&mut first, 0x11);
    fill(&mut second, 0x22);

    let mut first_block = Aiocb::zeroed();
    first_block.fildes = fd;
    first_block.buf = first.as_mut_ptr().cast::<c_void>();
    first_block.nbytes = first.len();
    first_block.offset = 0;
    let mut second_block = Aiocb::zeroed();
    second_block.fildes = fd;
    second_block.buf = second.as_mut_ptr().cast::<c_void>();
    second_block.nbytes = second.len();
    second_block.offset = 4096;

    // SAFETY: both blocks and buffers stay live through the waits.
    let first_submit = unsafe { aio_write((&mut first_block as *mut Aiocb).cast::<c_void>()) };
    // SAFETY: as above.
    let second_submit = unsafe { aio_write((&mut second_block as *mut Aiocb).cast::<c_void>()) };

    let mut woke_on_completion = false;
    if first_submit == 0 && second_submit == 0 {
        let list = [
            &first_block as *const Aiocb as *const c_void,
            &second_block as *const Aiocb as *const c_void,
        ];
        // SAFETY: the list and timeout are readable for the call.
        let result = unsafe { aio_suspend(list.as_ptr(), 2, &WAIT) };
        let first_done = first_block.error() != EINPROGRESS;
        let second_done = second_block.error() != EINPROGRESS;
        woke_on_completion = result == 0 && (first_done || second_done);
        if first_done {
            woke_on_completion &= first_block.value() == 4096;
        }
        if second_done {
            woke_on_completion &= second_block.value() == 4096;
        }
    }

    let (first_error, first_return) = wait(&first_block);
    let (second_error, second_return) = wait(&second_block);

    let mut read_first = [0u8; 4096];
    let mut read_second = [0u8; 4096];
    let first_read = read_back(fd, &mut read_first, 0);
    let second_read = read_back(fd, &mut read_second, 4096);

    state.check(
        "completion-order",
        first_submit == 0
            && second_submit == 0
            && woke_on_completion
            && first_error == 0
            && first_return == 4096
            && second_error == 0
            && second_return == 4096
            && first_read == 4096
            && second_read == 4096
            && read_first == first
            && read_second == second,
        format_args!(
            "submit={}/{} woke={} first={}/{} second={}/{} read={}/{}",
            first_submit,
            second_submit,
            woke_on_completion,
            first_error,
            first_return,
            second_error,
            second_return,
            first_read,
            second_read
        ),
    );
    close_and_unlink(fd, &path);
}

fn row_cancel(state: &mut State) {
    let (fd, path) = create_file("cancel");
    if fd < 0 {
        state.check("cancel", false, format_args!("open_errno={}", errno()));
        return;
    }
    let mut buffer = [0u8; 4096];
    fill(&mut buffer, 0x33);
    let mut block = Aiocb::zeroed();
    block.fildes = fd;
    block.buf = buffer.as_mut_ptr().cast::<c_void>();
    block.nbytes = buffer.len();
    block.offset = 0;

    // SAFETY: the block and buffer stay live through the completion wait.
    let submitted = unsafe { aio_write((&mut block as *mut Aiocb).cast::<c_void>()) };
    let mut cancel_result = -1;
    if submitted == 0 {
        // SAFETY: the block is queued and live.
        cancel_result = unsafe { aio_cancel(fd, (&mut block as *mut Aiocb).cast::<c_void>()) };
    }
    let consistent = if submitted != 0 {
        false
    } else {
        let (error, value) = wait(&block);
        match cancel_result {
            AIO_CANCELED => error == ECANCELED && value == -1,
            AIO_NOTCANCELED | AIO_ALLDONE => error == 0 && value == buffer.len() as isize,
            _ => false,
        }
    };

    // SAFETY: the completed block is live; the descriptor is open.
    let second = unsafe { aio_cancel(fd, (&mut block as *mut Aiocb).cast::<c_void>()) };
    // SAFETY: a null block is the cancel-all form; fd -1 must be rejected.
    let invalid = unsafe { aio_cancel(-1, core::ptr::null_mut()) };
    let invalid_errno = errno();

    state.check(
        "cancel",
        submitted == 0
            && consistent
            && second == AIO_ALLDONE
            && invalid == -1
            && invalid_errno == EBADF,
        format_args!(
            "submit={} cancel={} consistent={} second={} invalid={}/{}",
            submitted, cancel_result, consistent, second, invalid, invalid_errno
        ),
    );
    close_and_unlink(fd, &path);
}

fn row_suspend_timeout(state: &mut State) {
    let mut fds: [c_int; 2] = [0; 2];
    // SAFETY: the two-element array is writable.
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        state.check(
            "suspend-timeout",
            false,
            format_args!("pipe_errno={}", errno()),
        );
        return;
    }
    let mut buffer = [0u8; 16];
    let mut block = Aiocb::zeroed();
    block.fildes = fds[0];
    block.buf = buffer.as_mut_ptr().cast::<c_void>();
    block.nbytes = buffer.len();
    block.offset = 0;

    // SAFETY: the block and buffer stay live; the read end blocks on the empty pipe.
    let submitted = unsafe { aio_read((&mut block as *mut Aiocb).cast::<c_void>()) };
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    let list = [&block as *const Aiocb as *const c_void];
    // SAFETY: the list and timeout are readable for the call.
    let result = unsafe { aio_suspend(list.as_ptr(), 1, &timeout) };
    let timeout_errno = errno();
    let timed_out = result == -1 && timeout_errno == EAGAIN;

    let byte = [b'x'];
    // SAFETY: the write end is open and the one-byte buffer is readable.
    let wrote = unsafe { write(fds[1], byte.as_ptr().cast::<c_void>(), 1) };
    let (error, value) = wait(&block);

    state.check(
        "suspend-timeout",
        submitted == 0
            && timed_out
            && wrote == 1
            && error == 0
            && value == 1
            && buffer[0] == b'x',
        format_args!(
            "submit={} suspend={}/{} wrote={} wait={}/{} byte={}",
            submitted, result, timeout_errno, wrote, error, value, buffer[0]
        ),
    );
    // SAFETY: both descriptors are ours.
    unsafe {
        close(fds[0]);
        close(fds[1]);
    }
}

fn row_submit_errors(state: &mut State) {
    let (fd, path) = create_file("errors");
    if fd < 0 {
        state.check(
            "submit-errors",
            false,
            format_args!("open_errno={}", errno()),
        );
        return;
    }
    let mut buffer = [0u8; 16];

    let mut bad_fd = Aiocb::zeroed();
    bad_fd.fildes = -1;
    bad_fd.buf = buffer.as_mut_ptr().cast::<c_void>();
    bad_fd.nbytes = buffer.len();
    bad_fd.offset = 0;
    // SAFETY: the block and buffer are live for the failed submission.
    let bad_fd_result = unsafe { aio_read((&mut bad_fd as *mut Aiocb).cast::<c_void>()) };
    let bad_fd_errno = errno();
    let bad_fd_state = bad_fd.error() == EBADF && bad_fd.value() == -1;

    let mut bad_op = Aiocb::zeroed();
    bad_op.fildes = fd;
    bad_op.buf = buffer.as_mut_ptr().cast::<c_void>();
    bad_op.nbytes = 1;
    bad_op.offset = 0;
    // SAFETY: the block is live for the failed submission.
    let bad_op_result = unsafe { aio_fsync(0, (&mut bad_op as *mut Aiocb).cast::<c_void>()) };
    let bad_op_errno = errno();
    let bad_op_state = bad_op.error() == EINVAL && bad_op.value() == -1;

    let mut bad_event = Aiocb::zeroed();
    bad_event.fildes = fd;
    bad_event.buf = buffer.as_mut_ptr().cast::<c_void>();
    bad_event.nbytes = 1;
    bad_event.offset = 0;
    bad_event.notify_thread();
    // SAFETY: the block is live for the failed submission.
    let bad_event_result = unsafe { aio_write((&mut bad_event as *mut Aiocb).cast::<c_void>()) };
    let bad_event_errno = errno();
    let bad_event_state = bad_event.error() == EINVAL;

    // SAFETY: a null list with a negative count is the validation path.
    let negative = unsafe { aio_suspend(core::ptr::null(), -1, core::ptr::null()) };
    // SAFETY: a null list with a positive count is the EFAULT path.
    let null_list = unsafe { aio_suspend(core::ptr::null(), 1, core::ptr::null()) };
    let null_list_errno = errno();
    set_errno(0);
    // SAFETY: a zero count returns without touching the list.
    let zero_count = unsafe { aio_suspend(core::ptr::null(), 0, core::ptr::null()) };
    let zero_errno = errno();
    // SAFETY: the null block validation path.
    let null_error = unsafe { aio_error(core::ptr::null()) };
    let null_error_errno = errno();
    // SAFETY: the null block validation path.
    let null_return = unsafe { aio_return(core::ptr::null_mut()) };
    let null_return_errno = errno();

    state.check(
        "submit-errors",
        bad_fd_result == -1
            && bad_fd_errno == EBADF
            && bad_fd_state
            && bad_op_result == -1
            && bad_op_errno == EINVAL
            && bad_op_state
            && bad_event_result == -1
            && bad_event_errno == EINVAL
            && bad_event_state
            && negative == -1
            && null_list == -1
            && null_list_errno == EFAULT
            && zero_count == 0
            && zero_errno == 0
            && null_error == -1
            && null_error_errno == EINVAL
            && null_return == -1
            && null_return_errno == EINVAL,
        format_args!(
            "fd={}/{} op={}/{} event={}/{} suspend={}/{}/{} zero={}/{} null={}/{} {}",
            bad_fd_result,
            bad_fd_errno,
            bad_op_result,
            bad_op_errno,
            bad_event_result,
            bad_event_errno,
            negative,
            null_list,
            zero_count,
            zero_count,
            zero_errno,
            null_error,
            null_error_errno,
            null_return
        ),
    );
    close_and_unlink(fd, &path);
}

fn row_fsync(state: &mut State) {
    let (fd, path) = create_file("fsync");
    if fd < 0 {
        state.check("fsync", false, format_args!("open_errno={}", errno()));
        return;
    }
    let data = [0x5au8; 1024];
    // SAFETY: the data buffer is readable for its length.
    let wrote = unsafe { write(fd, data.as_ptr().cast::<c_void>(), data.len()) };

    let mut sync_block = Aiocb::zeroed();
    sync_block.fildes = fd;
    // SAFETY: the block is live through the completion wait.
    let sync_submit = unsafe { aio_fsync(O_SYNC, (&mut sync_block as *mut Aiocb).cast::<c_void>()) };
    let (sync_error, sync_return) = if sync_submit == 0 {
        wait(&sync_block)
    } else {
        (errno(), -1)
    };

    let mut data_block = Aiocb::zeroed();
    data_block.fildes = fd;
    // SAFETY: the block is live through the completion wait.
    let data_submit = unsafe { aio_fsync(O_DSYNC, (&mut data_block as *mut Aiocb).cast::<c_void>()) };
    let (data_error, data_return) = if data_submit == 0 {
        wait(&data_block)
    } else {
        (errno(), -1)
    };

    state.check(
        "fsync",
        wrote == data.len() as isize
            && sync_submit == 0
            && sync_error == 0
            && sync_return == 0
            && data_submit == 0
            && data_error == 0
            && data_return == 0,
        format_args!(
            "write={} sync={}/{} data={}/{}",
            wrote, sync_error, sync_return, data_error, data_return
        ),
    );
    close_and_unlink(fd, &path);
}

fn row_accepted_file(state: &mut State) {
    let (fd, path) = create_file("accepted");
    let mut pipe_fds: [c_int; 2] = [0; 2];
    // SAFETY: the two-element array is writable.
    if fd < 0 || unsafe { pipe(pipe_fds.as_mut_ptr()) } != 0 {
        state.check(
            "accepted-file",
            false,
            format_args!("open_errno={}", errno()),
        );
        return;
    }
    let mut buffer = [0u8; 8];
    let mut block = Aiocb::zeroed();
    block.fildes = pipe_fds[0];
    block.buf = buffer.as_mut_ptr().cast::<c_void>();
    block.nbytes = buffer.len();
    block.offset = 0;
    // SAFETY: the block and buffer stay live through the completion wait.
    let submitted = unsafe { aio_read((&mut block as *mut Aiocb).cast::<c_void>()) };

    // Close the submitted read end and reuse its number for a different file. The accepted file
    // must survive in the job; the worker must not reopen the integer number.
    // SAFETY: the descriptor is ours and the path is readable.
    let closed = unsafe { close(pipe_fds[0]) };
    let reused = unsafe { open(path.as_ptr(), O_RDWR, 0o600 as c_int) };
    let reused_number = reused == pipe_fds[0];

    let byte = [b'q'];
    // SAFETY: the write end is open and the one-byte buffer is readable.
    let wrote = unsafe { write(pipe_fds[1], byte.as_ptr().cast::<c_void>(), 1) };
    let (error, value) = if submitted == 0 {
        wait(&block)
    } else {
        (errno(), -1)
    };

    state.check(
        "accepted-file",
        submitted == 0
            && closed == 0
            && reused_number
            && wrote == 1
            && error == 0
            && value == 1
            && buffer[0] == b'q',
        format_args!(
            "submit={} closed={} reused={} wrote={} wait={}/{} byte={}",
            submitted, closed, reused_number, wrote, error, value, buffer[0]
        ),
    );
    // SAFETY: every descriptor and the path are owned by this row.
    unsafe {
        close(fd);
        if reused >= 0 {
            close(reused);
        }
        close(pipe_fds[1]);
        unlink(path.as_ptr());
    }
}

fn row_listio(state: &mut State) {
    let (fd, path) = create_file("listio");
    if fd < 0 {
        state.check(
            "listio",
            false,
            format_args!("open_errno={}", errno()),
        );
        return;
    }
    let mut first = [0u8; 2048];
    let mut second = [0u8; 2048];
    fill(&mut first, 0x31);
    fill(&mut second, 0x42);

    let mut first_block = Aiocb::zeroed();
    first_block.fildes = fd;
    first_block.buf = first.as_mut_ptr().cast::<c_void>();
    first_block.nbytes = first.len();
    first_block.offset = 0;
    first_block.lio_opcode = LIO_WRITE;
    let mut second_block = Aiocb::zeroed();
    second_block.fildes = fd;
    second_block.buf = second.as_mut_ptr().cast::<c_void>();
    second_block.nbytes = second.len();
    second_block.offset = 4096;
    second_block.lio_opcode = LIO_WRITE;

    let list = [
        &mut first_block as *mut Aiocb as *mut c_void,
        &mut second_block as *mut Aiocb as *mut c_void,
    ];
    // SAFETY: both blocks and buffers stay live through the wait.
    let listed = unsafe { lio_listio(LIO_WAIT, list.as_ptr(), 2, core::ptr::null_mut()) };
    let listed_errno = errno();
    let (first_error, first_return) = wait(&first_block);
    let (second_error, second_return) = wait(&second_block);

    let mut first_read = [0u8; 2048];
    let mut second_read = [0u8; 2048];
    let first_count = read_back(fd, &mut first_read, 0);
    let second_count = read_back(fd, &mut second_read, 4096);

    state.check(
        "listio",
        listed == 0
            && listed_errno == 0
            && first_error == 0
            && first_return == first.len() as isize
            && second_error == 0
            && second_return == second.len() as isize
            && first_count == first.len() as isize
            && second_count == second.len() as isize
            && first_read == first
            && second_read == second,
        format_args!(
            "list={}/{} first={}/{} second={}/{} read={}/{}",
            listed,
            listed_errno,
            first_error,
            first_return,
            second_error,
            second_return,
            first_count,
            second_count
        ),
    );
    close_and_unlink(fd, &path);
}

fn child_cycle(seed: u8, suffix: &str) -> c_int {
    let (fd, path) = create_file(suffix);
    if fd < 0 {
        return 1;
    }
    let mut write_buffer = [0u8; 2048];
    let mut read_buffer = [0u8; 2048];
    fill(&mut write_buffer, seed);

    let mut write_block = Aiocb::zeroed();
    write_block.fildes = fd;
    write_block.buf = write_buffer.as_mut_ptr().cast::<c_void>();
    write_block.nbytes = write_buffer.len();
    write_block.offset = 0;
    // SAFETY: the block and buffer stay live through the completion wait.
    let write_submit = unsafe { aio_write((&mut write_block as *mut Aiocb).cast::<c_void>()) };
    let (write_error, write_return) = if write_submit == 0 {
        wait(&write_block)
    } else {
        (errno(), -1)
    };

    let mut read_block = Aiocb::zeroed();
    read_block.fildes = fd;
    read_block.buf = read_buffer.as_mut_ptr().cast::<c_void>();
    read_block.nbytes = read_buffer.len();
    read_block.offset = 0;
    // SAFETY: the block and buffer stay live through the completion wait.
    let read_submit = unsafe { aio_read((&mut read_block as *mut Aiocb).cast::<c_void>()) };
    let (read_error, read_return) = if read_submit == 0 {
        wait(&read_block)
    } else {
        (errno(), -1)
    };

    let ok = write_submit == 0
        && write_error == 0
        && write_return == write_buffer.len() as isize
        && read_submit == 0
        && read_error == 0
        && read_return == read_buffer.len() as isize
        && write_buffer == read_buffer;
    close_and_unlink(fd, &path);
    if ok { 0 } else { 1 }
}

fn exit_ok(status: c_int) -> bool {
    status & 0x7f == 0 && (status >> 8) & 0xff == 0
}

fn row_two_processes(state: &mut State) {
    // SAFETY: fork has no pointer preconditions.
    let first = unsafe { fork() };
    if first == 0 {
        // SAFETY: the child leaves without returning through the parent's frames.
        unsafe { _exit(child_cycle(0x51, "child-a")) }
    }
    // SAFETY: fork has no pointer preconditions.
    let second = unsafe { fork() };
    if second == 0 {
        // SAFETY: the child leaves without returning through the parent's frames.
        unsafe { _exit(child_cycle(0x62, "child-b")) }
    }

    let mut first_status = -1;
    let mut second_status = -1;
    let first_wait = if first > 0 {
        // SAFETY: the pid came from fork and the status slot is writable.
        unsafe { waitpid(first, &mut first_status, 0) }
    } else {
        -1
    };
    let second_wait = if second > 0 {
        // SAFETY: the pid came from fork and the status slot is writable.
        unsafe { waitpid(second, &mut second_status, 0) }
    } else {
        -1
    };

    state.check(
        "two-processes",
        first > 0
            && second > 0
            && first_wait == first
            && second_wait == second
            && exit_ok(first_status)
            && exit_ok(second_status),
        format_args!(
            "pids={}/{} waits={}/{} status={}/{}",
            first, second, first_wait, second_wait, first_status, second_status
        ),
    );
}

fn row_submit_result(state: &mut State, expect_stub: bool) {
    let (fd, path) = create_file(if expect_stub { "mutation" } else { "submit" });
    if fd < 0 {
        state.check(
            "submit-result",
            false,
            format_args!("open_errno={}", errno()),
        );
        return;
    }
    let mut buffer = [0u8; 64];
    fill(&mut buffer, 0x77);
    let mut block = Aiocb::zeroed();
    block.fildes = fd;
    block.buf = buffer.as_mut_ptr().cast::<c_void>();
    block.nbytes = buffer.len();
    block.offset = 0;

    // SAFETY: the block and buffer are live for the whole request.
    let submitted = unsafe { aio_write((&mut block as *mut Aiocb).cast::<c_void>()) };
    let submitted_errno = errno();
    let passed = if expect_stub {
        if submitted == 0 {
            let _ = wait(&block);
        }
        submitted == -1 && submitted_errno == ENOSYS
    } else if submitted == 0 {
        let (error, value) = wait(&block);
        error == 0 && value == buffer.len() as isize
    } else {
        false
    };

    state.check(
        "submit-result",
        passed,
        format_args!(
            "stub={} submit={}/{} passed={}",
            expect_stub, submitted, submitted_errno, passed
        ),
    );
    close_and_unlink(fd, &path);
}

fn run_normal() -> c_int {
    let mut state = State::begin(TOPIC);
    row_write_read_back(&mut state);
    row_completion_order(&mut state);
    row_cancel(&mut state);
    row_suspend_timeout(&mut state);
    row_submit_errors(&mut state);
    row_fsync(&mut state);
    row_accepted_file(&mut state);
    row_listio(&mut state);
    row_two_processes(&mut state);
    row_submit_result(&mut state, false);
    state.finish()
}

fn run_mutation(name: &str) -> c_int {
    let mut state = State {
        topic: TOPIC,
        total: 0,
        passed: 0,
        failed: 0,
    };
    mutation_begin(TOPIC, name);
    match name {
        "stub-accepted" => row_submit_result(&mut state, true),
        _ => state.check(name, false, format_args!("unknown mutation")),
    }
    mutation_end(&state, name)
}

fn argument_is(argument: *const c_char, expected: &[u8]) -> bool {
    let mut cursor = argument as *const u8;
    for byte in expected {
        // SAFETY: the caller supplies a NUL-terminated argv entry.
        if unsafe { *cursor } != *byte {
            return false;
        }
        // SAFETY: advance within the same NUL-terminated string.
        cursor = unsafe { cursor.add(1) };
    }
    // SAFETY: the expected text is a prefix; the next byte must end the string.
    (unsafe { *cursor }) == 0
}

#[unsafe(no_mangle)]
pub extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    let mut failures = run_normal();
    let mut index = 1;
    while index < argc {
        // SAFETY: index is inside argv, which is NUL-terminated.
        let argument = unsafe { *argv.add(index as usize) };
        if argument_is(argument, b"--all") {
            failures |= run_mutation("stub-accepted");
        }
        index += 1;
    }
    if failures == 0 { 0 } else { 1 }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    emit(format_args!("CONFORM {TOPIC} panic\n"));
    loop {
        core::hint::spin_loop();
    }
}
