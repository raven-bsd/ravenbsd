// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the `errno` cell.

use super::*;
use crate::ffi::TestLock;
use core::cell::UnsafeCell;
use raven_libc_tls::Pthread;

std::thread_local! {
    /// A host thread's own thread control block; the slot resolves its `errno_val` field exactly
    /// as the target resolves the installed one.
    static TCB: UnsafeCell<Pthread> = const { UnsafeCell::new(Pthread::new(0)) };
}

/// The calling thread's `errno` cell, through the production [`cell_for`] resolution.
unsafe fn thread_slot() -> *mut c_int {
    TCB.with(|tcb| {
        // SAFETY: the slot is called only by the thread that owns this TCB, and `cell_for` only
        // computes the address of its `errno_val` field.
        let tcb = unsafe { &*tcb.get() };
        cell_for(tcb.thread_pointer())
    })
}

#[test]
fn set_and_get_round_trip() {
    let _guard = TestLock::acquire();
    set_raw(7);
    assert_eq!(get(), 7);
    set(Errno::from_generated(raven_libc_abi::errno::ERANGE));
    assert_eq!(get(), 34);
}

#[test]
fn the_pointer_reaches_the_same_cell() {
    let _guard = crate::ffi::TestLock::acquire();
    set_raw(0);
    // SAFETY: `ptr()` is the address of the static cell.
    unsafe { *ptr() = 99 };
    assert_eq!(get(), 99);
}

#[test]
fn platform_errors_store_their_number() {
    let _guard = crate::ffi::TestLock::acquire();
    set_platform(raven_libc_platform::Errno::ENOSYS);
    assert_eq!(
        get(),
        i32::from(Errno::from_generated(raven_libc_abi::errno::ENOSYS).0)
    );
}

#[test]
fn a_zero_value_is_stored_like_any_other() {
    let _guard = crate::ffi::TestLock::acquire();
    set_raw(12);
    set_raw(0);
    assert_eq!(get(), 0);
}

#[test]
fn c_errno_is_per_thread() {
    let _guard = crate::ffi::TestLock::acquire();
    // SAFETY: the slot resolves the calling thread's live TCB `errno_val` cell.
    unsafe { install_slot(thread_slot) };
    let written = std::sync::Arc::new(std::sync::Barrier::new(2));
    let read = std::sync::Arc::new(std::sync::Barrier::new(2));
    let first_written = written.clone();
    let first_read = read.clone();
    let first = std::thread::spawn(move || {
        set_raw(11);
        first_written.wait();
        first_read.wait();
        (ptr() as usize, get())
    });
    written.wait();
    set_raw(22);
    read.wait();
    let (first_address, first_value) = first.join().expect("thread A");
    let second_address = ptr() as usize;
    let second_value = get();
    assert_eq!(
        first_value, 11,
        "thread A read the value another thread stored"
    );
    assert_eq!(second_value, 22, "thread B reads its own value");
    assert_ne!(
        first_address, second_address,
        "two threads returned the same errno address"
    );
}

#[test]
fn setfsuid_unsupported_reports_enosys() {
    let _guard = crate::ffi::TestLock::acquire();
    set_raw(0);
    assert_eq!(
        setfsuid_unsupported(),
        u32::MAX,
        "the refused call reports failure"
    );
    assert_eq!(
        get(),
        78,
        "the unsupported path reports ENOSYS, not ENOTSOCK"
    );
}
