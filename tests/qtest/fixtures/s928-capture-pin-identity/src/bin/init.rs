// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S928 controller: forks a 1 MiB COW buffer, releases one child's holds at teardown, then runs
//! two independent 1 MiB READ captures from the parent and a second forked child.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Mapped buffers and raw fork/thread syscalls; every block has SAFETY.

use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys;
use raven_s928_capture_pin_identity::{
    O_RDWR, PAGE, all_equal, close, fill, map_anonymous, map_initfs_image, nanosleep, open, read,
    unmap,
};

entry!(main);

const SERVER: &str = "/server";
const LEN: usize = 1024 * 1024;
const RETRIES: usize = 2000;
/// `PROC_FORK` (S50b) is a raw kernel constant, not a `raven_abi::syscall` variant.
const PROC_FORK: usize = 0x39;
const PARENT_PATTERN: u8 = 0x5a;
const CHILD_PATTERN: u8 = 0xa5;
const SERVER_PATTERN: u8 = 0x77;

/// Control handle inherited by the forked capture child.
static CONTROL: AtomicU32 = AtomicU32::new(Handle::NONE.0);

fn fail(step: &str) -> ! {
    println!("s928: failed {step}");
    sys::exit(1)
}

fn open_retry(path: &str) -> Result<Handle, Errno> {
    let mut attempt = 0usize;
    while attempt < RETRIES {
        match open(path, O_RDWR) {
            Ok(handle) => return Ok(handle),
            Err(Errno::ENOENT) => {
                let _ = nanosleep(1_000_000);
                attempt = attempt.saturating_add(1);
            }
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

fn spawn_child(initfs: &Initfs<'_>, path: &str) -> Result<Handle, Errno> {
    spawn(
        initfs,
        path,
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|_| Errno::EIO)
}

fn fork_thread(entry: extern "C" fn(usize) -> !, arg: usize) -> (Handle, usize, usize) {
    let stack = match sys::map_anonymous(2 * PAGE) {
        Ok(stack) => stack,
        Err(_) => fail("child stack"),
    };
    let stack_top = stack.saturating_add(2 * PAGE);
    // SAFETY: PROC_FORK takes the scalar self-process handle and a zero flag word; every non-zero
    // flag bit is EINVAL in v1.
    let raw = unsafe { sys::syscall2(PROC_FORK, Handle::SELF_PROC.0 as usize, 0) };
    let child = match Errno::from_ret(raw) {
        Ok(value) => Handle(value as u32),
        Err(error) => {
            println!("s928: fork raw={raw} error={error:?}");
            fail("fork")
        }
    };
    if sys::thread_create(child, entry as *const () as usize, stack_top, arg).is_err() {
        fail("fork thread");
    }
    (child, stack, 2 * PAGE)
}

fn wait_child(child: Handle, stack: usize, stack_len: usize, step: &str) {
    let mut code = -1i32;
    // SAFETY: PROC_WAIT takes the child process handle and a live writable i32 status word.
    let waited = unsafe {
        sys::syscall2(
            raven_abi::syscall::Syscall::PROC_WAIT as usize,
            child.0 as usize,
            &mut code as *mut i32 as usize,
        )
    };
    if Errno::from_ret(waited).is_err() || code != 0 {
        fail(step);
    }
    let _ = sys::handle_close(child);
    let _ = unmap(stack, stack_len);
}

/// Child that leaves the inherited COW pages untouched and exits, so its teardown releases the
/// parent's frame holds.
extern "C" fn idle_entry(_arg: usize) -> ! {
    let _ = nanosleep(10_000_000);
    sys::thread_exit(0)
}

/// Child that makes every page private, then captures the whole buffer concurrently with the
/// parent.
extern "C" fn capture_entry(base: usize) -> ! {
    let control = Handle(CONTROL.load(Ordering::Relaxed));
    // SAFETY: `base` is the 1 MiB writable mapping inherited from the parent.
    unsafe { fill(base, LEN, CHILD_PATTERN) };
    // SAFETY: `base` is the live 1 MiB mapping of this process.
    let buffer = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, LEN) };
    if read(control, buffer) != Ok(LEN) {
        sys::thread_exit(1);
    }
    // SAFETY: the server filled the captured range.
    if !unsafe { all_equal(base, LEN, SERVER_PATTERN) } {
        sys::thread_exit(2);
    }
    println!("s928: child read ok");
    sys::thread_exit(0)
}

fn main(_args: raven_rt::Args) -> i32 {
    let image = match map_initfs_image() {
        Ok(image) => image,
        Err(_) => fail("initfs map"),
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => fail("initfs parse"),
    };
    if spawn_child(&initfs, SERVER).is_err() {
        fail("server spawn");
    }
    let control = match open_retry("s928:buf") {
        Ok(handle) => handle,
        Err(_) => fail("server did not register"),
    };
    CONTROL.store(control.0, Ordering::Relaxed);

    let base = match map_anonymous(LEN) {
        Ok(base) => base as usize,
        Err(_) => fail("buffer map"),
    };
    // SAFETY: `base` is a writable private mapping of LEN bytes.
    unsafe { fill(base, LEN, PARENT_PATTERN) };

    // First fork: the child exits without touching the buffer, so teardown releases every hold.
    let (idle, idle_stack, idle_len) = fork_thread(idle_entry, 0);
    wait_child(idle, idle_stack, idle_len, "idle wait");

    // Make the parent's pages private before the second fork. The first child's exit removed its
    // holds, so these writable faults keep the same frames.
    // SAFETY: `base` is still the live 1 MiB mapping.
    unsafe { fill(base, LEN, PARENT_PATTERN) };

    // Second fork: the child makes its copy private and captures the full buffer; the parent does
    // the same concurrently.
    let (worker, worker_stack, worker_len) = fork_thread(capture_entry, base);
    // SAFETY: `base` is the live 1 MiB mapping.
    unsafe { fill(base, LEN, PARENT_PATTERN) };
    // SAFETY: `base` is the live 1 MiB mapping.
    let buffer = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, LEN) };
    if read(control, buffer) != Ok(LEN) {
        fail("parent read");
    }
    // SAFETY: the server filled the captured range.
    if !unsafe { all_equal(base, LEN, SERVER_PATTERN) } {
        fail("parent data");
    }
    println!("s928: read ok");
    wait_child(worker, worker_stack, worker_len, "child wait");
    println!("s928: child ok");

    let _ = unmap(base, LEN);
    let _ = close(control);
    println!("s928: matrix ok");
    0
}
