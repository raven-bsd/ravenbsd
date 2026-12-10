// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S995 target probe.
//!
//! Joiner A blocks in `pthread_join` on worker B. The controller cancels A and joins it:
//! A must wake, run its cleanup handler and return `PTHREAD_CANCELED` from the join. B is
//! released afterwards and must still be joinable, proving the cancelled join did not detach
//! or reap its target.

use core::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

/// `PTHREAD_CANCELED` is `((void *)-1)`.
const PTHREAD_CANCELED: *mut c_void = usize::MAX as *mut c_void;
/// Airborne work result of worker B.
const B_RESULT: usize = 0x42;

static B_THREAD: AtomicUsize = AtomicUsize::new(0);
static A_STARTED: AtomicUsize = AtomicUsize::new(0);
static A_RETURNED: AtomicUsize = AtomicUsize::new(0);
static RELEASE_B: AtomicUsize = AtomicUsize::new(0);
static CLEANUPS: AtomicUsize = AtomicUsize::new(0);

/// The Rust `cancel::Cleanup` layout the libc cleanup entry points write.
#[repr(C)]
struct Cleanup {
    next: usize,
    function: extern "C" fn(*mut c_void),
    arg: *mut c_void,
}

unsafe extern "C" {
    fn pthread_create(
        thread: *mut usize,
        attr: *const c_void,
        start: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> i32;
    fn pthread_join(thread: usize, result: *mut *mut c_void) -> i32;
    fn pthread_cancel(thread: usize) -> i32;
    fn pthread_testcancel();
    fn pthread_yield();
    fn _pthread_cleanup_push(
        node: *mut Cleanup,
        function: extern "C" fn(*mut c_void),
        arg: *mut c_void,
    );
    fn _pthread_cleanup_pop(node: *mut Cleanup, run: i32);
}

extern "C" fn cleanup(_arg: *mut c_void) {
    CLEANUPS.fetch_add(1, Ordering::AcqRel);
}

extern "C" fn worker(_arg: *mut c_void) -> *mut c_void {
    while RELEASE_B.load(Ordering::Acquire) == 0 {
        // SAFETY: sched_yield has no arguments.
        unsafe { pthread_yield() };
    }
    B_RESULT as *mut c_void
}

extern "C" fn joiner(_arg: *mut c_void) -> *mut c_void {
    let mut node = Cleanup {
        next: 0,
        function: cleanup,
        arg: core::ptr::null_mut(),
    };
    // SAFETY: `node` lives on this thread's stack until the join returns or cancellation unwinds
    // it through the cleanup entry point.
    unsafe { _pthread_cleanup_push(&mut node, cleanup, core::ptr::null_mut()) };
    A_STARTED.store(1, Ordering::Release);
    // SAFETY: B_THREAD is published before this thread starts; the result pointer is unused.
    let _ = unsafe { pthread_join(B_THREAD.load(Ordering::Acquire), core::ptr::null_mut()) };
    // A normal return means cancellation did not deliver.
    // SAFETY: the node is still on this thread's cleanup list.
    unsafe { _pthread_cleanup_pop(&mut node, 0) };
    A_RETURNED.store(1, Ordering::Release);
    // SAFETY: this thread is live, so pthread_testcancel returns when no request is pending.
    unsafe { pthread_testcancel() };
    core::ptr::null_mut()
}

fn main() {
    println!("s995: start");
    let mut b = 0usize;
    // SAFETY: the out pointer is valid and the entry function has the C thread signature.
    let created = unsafe {
        pthread_create(
            &mut b,
            core::ptr::null(),
            worker,
            core::ptr::null_mut(),
        )
    };
    B_THREAD.store(b, Ordering::Release);
    let mut a = 0usize;
    // SAFETY: as above; the joiner reads B_THREAD after the Release store.
    let created_a = unsafe {
        pthread_create(
            &mut a,
            core::ptr::null(),
            joiner,
            core::ptr::null_mut(),
        )
    };
    if created != 0 || created_a != 0 {
        println!("s995: create FAIL");
        std::process::exit(1);
    }
    println!("s995: create ok");

    while A_STARTED.load(Ordering::Acquire) == 0 {
        // SAFETY: sched_yield has no arguments.
        unsafe { pthread_yield() };
    }
    // Let the joiner reach the blocking wait.
    for _ in 0..1_000 {
        // SAFETY: sched_yield has no arguments.
        unsafe { pthread_yield() };
    }

    // SAFETY: `a` is a live joinable thread.
    let cancelled = unsafe { pthread_cancel(a) };
    let mut a_result = core::ptr::null_mut();
    // SAFETY: `a` is joinable; the result pointer is valid.
    let joined = unsafe { pthread_join(a, &mut a_result) };
    let cleanups = CLEANUPS.load(Ordering::Acquire);
    let returned = A_RETURNED.load(Ordering::Acquire);

    // Release B only after A's cancelled join returned; B must still be joinable.
    RELEASE_B.store(1, Ordering::Release);
    let mut b_result = core::ptr::null_mut();
    // SAFETY: `b` is joinable and the result pointer is valid.
    let joined_b = unsafe { pthread_join(b, &mut b_result) };

    let mut ok = true;
    ok &= report("cancel accepted", cancelled == 0);
    ok &= report("cancelled join returned", joined == 0);
    ok &= report("cancel result", a_result == PTHREAD_CANCELED);
    ok &= report("cleanup ran", cleanups == 1);
    ok &= report("joiner did not return", returned == 0);
    ok &= report("target rejoined", joined_b == 0);
    ok &= report("target result", b_result as usize == B_RESULT);
    if ok {
        println!("s995: done");
    } else {
        println!("s995: FAIL");
        std::process::exit(1);
    }
}

fn report(name: &str, ok: bool) -> bool {
    if ok {
        println!("s995: {name} ok");
    } else {
        println!("s995: {name} FAIL");
    }
    ok
}
