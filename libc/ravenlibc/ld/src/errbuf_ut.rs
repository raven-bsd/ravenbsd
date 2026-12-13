// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

// The test installs thread-local C ABI provider functions.
#![allow(unsafe_code)]

use super::*;

use std::cell::{Cell, UnsafeCell};
use std::sync::{Arc, Barrier, Mutex};

thread_local! {
    static TEST_MESSAGE: UnsafeCell<[u8; MESSAGE_MAX]> = const { UnsafeCell::new([0; MESSAGE_MAX]) };
    static TEST_SEEN: Cell<i32> = const { Cell::new(1) };
}

unsafe extern "C" fn test_loc() -> *mut u8 {
    TEST_MESSAGE.with(|message| message.get() as *mut u8)
}

unsafe extern "C" fn test_seen() -> *mut i32 {
    TEST_SEEN.with(Cell::as_ptr)
}

unsafe extern "C" fn missing_loc() -> *mut u8 {
    core::ptr::null_mut()
}

unsafe extern "C" fn missing_seen() -> *mut i32 {
    core::ptr::null_mut()
}

fn provider() -> ErrorProvider {
    ErrorProvider {
        loc: test_loc,
        seen: test_seen,
    }
}

#[test]
fn the_fallback_returns_a_message_once_and_clears_it() {
    let mut buffer = ErrBuf::new();
    assert!(buffer.take_once().is_none());
    buffer.set(format_args!("dlsym: symbol not found"));
    assert_eq!(buffer.as_bytes(), b"dlsym: symbol not found");
    assert_eq!(buffer.take_once(), Some(&b"dlsym: symbol not found"[..]));
    assert!(buffer.take_once().is_none());
    buffer.set(format_args!("first"));
    buffer.clear();
    assert!(buffer.take_once().is_none());
}

#[test]
fn the_message_is_bounded_to_the_c_buffer() {
    let mut buffer = ErrBuf::new();
    buffer.set(format_args!("{}", "x".repeat(MESSAGE_MAX * 2)));
    assert_eq!(buffer.as_bytes().len(), MESSAGE_MAX - 1);
    assert_eq!(buffer.as_bytes().last(), Some(&b'x'));
}

#[test]
fn two_threads_keep_independent_provider_messages() {
    TEST_SEEN.with(|seen| seen.set(1));
    let mut buffer = ErrBuf::new();
    // SAFETY: the test callbacks return this thread's live TLS slots.
    unsafe { buffer.install_provider(provider()) };
    let buffer = Arc::new(Mutex::new(buffer));
    let barrier = Arc::new(Barrier::new(2));
    let mut workers = Vec::new();
    for (index, text) in ["thread-a", "thread-b"].into_iter().enumerate() {
        let buffer = Arc::clone(&buffer);
        let barrier = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            {
                let mut guard = buffer.lock().expect("lock");
                guard.set(format_args!("{text}-{index}"));
            }
            barrier.wait();
            let mut guard = buffer.lock().expect("lock");
            let message = guard.take_once().expect("own message");
            assert_eq!(message, format!("{text}-{index}").as_bytes());
            assert!(guard.take_once().is_none());
        }));
    }
    for worker in workers {
        worker.join().expect("worker");
    }
}

#[test]
fn a_null_provider_falls_back_to_the_process_buffer() {
    let mut buffer = ErrBuf::new();
    // SAFETY: both callbacks always return NULL, selecting owned fallback storage.
    unsafe {
        buffer.install_provider(ErrorProvider {
            loc: missing_loc,
            seen: missing_seen,
        });
    }
    buffer.set(format_args!("fallback"));
    assert_eq!(buffer.take_once(), Some(&b"fallback"[..]));
}

#[test]
fn the_provider_pointer_stays_valid_until_the_next_error() {
    TEST_SEEN.with(|seen| seen.set(1));
    let mut buffer = ErrBuf::new();
    // SAFETY: the test callbacks return this thread's live TLS slots.
    unsafe { buffer.install_provider(provider()) };
    buffer.set(format_args!("first message"));
    let pointer = buffer.take_once().expect("first");
    assert_eq!(pointer, b"first message");
    assert!(buffer.take_once().is_none());
    buffer.set(format_args!("second message"));
    // The same provider buffer is reused; the new message replaces the bytes.
    assert_eq!(buffer.take_once(), Some(&b"second message"[..]));
}
