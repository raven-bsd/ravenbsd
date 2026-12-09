// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks, // test calls into the C ABI under the fixtures it sets up
    clippy::manual_c_str_literals // byte literals keep the fixture names visible
)]

//! Host tests for the per-thread locale runtime and installed-data wiring.

use super::*;
use crate::ffi::TestLock;
use core::cell::UnsafeCell;
use core::ffi::c_int;
use raven_libc_locale::langinfo::{ABDAY_1, CODESET, RADIXCHAR, THOUSEP};
use raven_libc_tls::Pthread;
use std::sync::{Arc, Barrier};

std::thread_local! {
    static TCB: UnsafeCell<Pthread> = const { UnsafeCell::new(Pthread::new(0)) };
}

/// The calling thread's live `locale_ptr` slot through the production resolution path.
unsafe fn thread_slot() -> *mut usize {
    TCB.with(|tcb| {
        // SAFETY: only the owning thread touches its TCB; the address is the live field.
        let tcb = unsafe { &*tcb.get() };
        // SAFETY: `locale_ptr` is a `usize` field of the live TCB.
        unsafe {
            (tcb as *const Pthread as *mut u8)
                .add(core::mem::offset_of!(Pthread, locale_ptr))
                .cast::<usize>()
        }
    })
}

/// The installed `en_US.UTF-8` files for the host provider.
fn data(name: &[u8], file: &[u8]) -> Option<Vec<u8>> {
    if name != b"en_US.UTF-8" {
        return None;
    }
    let bytes: &[u8] = match file {
        b"LC_CTYPE" => include_bytes!("../../../raven-libc-locale/data/en_US.UTF-8/LC_CTYPE"),
        b"LC_NUMERIC" => include_bytes!("../../../raven-libc-locale/data/en_US.UTF-8/LC_NUMERIC"),
        b"LC_TIME" => include_bytes!("../../../raven-libc-locale/data/en_US.UTF-8/LC_TIME"),
        b"LC_COLLATE" => include_bytes!("../../../raven-libc-locale/data/en_US.UTF-8/LC_COLLATE"),
        b"LC_MONETARY" => {
            include_bytes!("../../../raven-libc-locale/data/en_US.UTF-8/LC_MONETARY")
        }
        b"LC_MESSAGES" => {
            include_bytes!("../../../raven-libc-locale/data/en_US.UTF-8/LC_MESSAGES")
        }
        _ => return None,
    };
    Some(bytes.to_vec())
}

fn setup() -> TestLock {
    let guard = TestLock::acquire();
    // SAFETY: the provider returns the calling thread's live slot; the data provider returns the
    // checked-in installed files.
    unsafe {
        install_thread_slot(thread_slot);
        install_data_provider(data);
    }
    install_environment(&[]);
    set_c(LC_ALL as c_int);
    guard
}

fn c_name() -> *mut c_char {
    b"C\0".as_ptr().cast::<c_char>().cast_mut()
}

fn set_c(category: c_int) {
    // SAFETY: a NUL-terminated literal.
    let result = unsafe { setlocale_impl(category, c_name()) };
    assert!(!result.is_null(), "setlocale({category}, C) failed");
}

fn set_global(name: &[u8]) {
    let mut text = name.to_vec();
    text.push(0);
    // SAFETY: the buffer is NUL terminated for the duration of the call.
    let result = unsafe { setlocale_impl(LC_ALL as c_int, text.as_ptr().cast()) };
    assert!(!result.is_null(), "setlocale(LC_ALL, {name:?}) failed");
}

unsafe fn langinfo(item: u32) -> Vec<u8> {
    // SAFETY: `nl_langinfo` returns a NUL-terminated string for the selected locale.
    let pointer = nl_langinfo_impl(item);
    // SAFETY: the pointer is a live NUL-terminated string for the process lifetime.
    unsafe { crate::ffi::cstr::slice(pointer) }.to_vec()
}

fn new_locale(name: &[u8]) -> *mut c_void {
    let mut text = name.to_vec();
    text.push(0);
    // SAFETY: the name is NUL terminated; base NULL means the C locale.
    unsafe {
        newlocale_impl(
            raven_libc_abi::misc::LC_ALL_MASK,
            text.as_ptr().cast(),
            core::ptr::null_mut(),
        )
    }
}

#[test]
fn uselocale_null_is_a_query() {
    let _guard = setup();
    let object = new_locale(b"en_US.UTF-8");
    assert!(!object.is_null(), "newlocale(en_US.UTF-8) failed");
    // SAFETY: `object` is a live locale from newlocale.
    let previous = unsafe { uselocale_impl(object) };
    assert_eq!(
        previous as usize, GLOBAL_SENTINEL,
        "first selection was global"
    );
    // SAFETY: forwarded locale contract; a NULL argument queries.
    let queried = unsafe { uselocale_impl(core::ptr::null_mut()) };
    assert_eq!(
        queried, object,
        "uselocale(NULL) must return the selected object"
    );
    assert_eq!(
        unsafe { langinfo(THOUSEP) },
        b",",
        "the query changed the locale"
    );
    // SAFETY: clear the thread selection before freeing the object.
    unsafe { uselocale_impl(GLOBAL_SENTINEL as *mut c_void) };
    // SAFETY: the object is no longer selected.
    unsafe { freelocale_impl(object) };
}

#[test]
fn two_threads_have_their_own_locale() {
    let _guard = setup();
    let entered = Arc::new(Barrier::new(2));
    let read = Arc::new(Barrier::new(2));
    let child_entered = entered.clone();
    let child_read = read.clone();
    let child = std::thread::spawn(move || {
        let object = new_locale(b"en_US.UTF-8");
        assert!(!object.is_null());
        // SAFETY: live object from newlocale on this thread.
        unsafe { uselocale_impl(object) };
        let value = unsafe { langinfo(THOUSEP) };
        child_entered.wait();
        child_read.wait();
        value
    });
    entered.wait();
    let main_value = unsafe { langinfo(THOUSEP) };
    read.wait();
    let child_value = child.join().expect("thread A");
    assert_eq!(child_value, b",", "thread A lost its en_US locale");
    assert_eq!(main_value, b"", "thread B saw thread A's locale");
}

#[test]
fn freelocale_does_not_change_another_selection() {
    let _guard = setup();
    let selected = new_locale(b"en_US.UTF-8");
    let other = new_locale(b"en_US.UTF-8");
    assert!(!selected.is_null() && !other.is_null());
    // SAFETY: live objects from newlocale.
    unsafe { uselocale_impl(selected) };
    // SAFETY: `other` is not selected by this thread.
    unsafe { freelocale_impl(other) };
    assert_eq!(unsafe { langinfo(THOUSEP) }, b",");
    // SAFETY: forwarded query.
    let current = unsafe { uselocale_impl(core::ptr::null_mut()) };
    assert_eq!(
        current, selected,
        "an unrelated freelocale changed the selection"
    );
    // SAFETY: clear the selection before freeing the selected object.
    unsafe { uselocale_impl(GLOBAL_SENTINEL as *mut c_void) };
    // SAFETY: `selected` is no longer selected.
    unsafe { freelocale_impl(selected) };
}

#[test]
fn setlocale_empty_name_reads_the_environment() {
    let _guard = setup();
    install_environment(&[(b"LC_ALL", b"en_US.UTF-8")]);
    // SAFETY: an empty NUL-terminated name selects the environment.
    let result = unsafe { setlocale_impl(LC_ALL as c_int, b"\0".as_ptr().cast()) };
    assert!(!result.is_null(), "setlocale(\"\") failed");
    // SAFETY: the result is a live C string until the next setlocale.
    assert_eq!(unsafe { crate::ffi::cstr::slice(result) }, b"en_US.UTF-8");
    assert_eq!(unsafe { langinfo(CODESET) }, b"UTF-8");
    assert_eq!(unsafe { langinfo(RADIXCHAR) }, b".");
    assert_eq!(unsafe { langinfo(THOUSEP) }, b",");
    assert_eq!(unsafe { langinfo(ABDAY_1) }, b"Sun");
}

#[test]
fn an_unknown_name_fails_and_keeps_the_selection() {
    let _guard = setup();
    set_global(b"en_US.UTF-8");
    // SAFETY: the name is NUL terminated.
    let result = unsafe { setlocale_impl(LC_CTYPE as c_int, b"xx_YY\0".as_ptr().cast()) };
    assert!(result.is_null(), "an uninstalled locale was accepted");
    assert_eq!(crate::ffi::errno::get(), 22, "expected EINVAL");
    // SAFETY: forwarded query.
    let query = unsafe { setlocale_impl(LC_CTYPE as c_int, core::ptr::null()) };
    assert!(!query.is_null());
    // SAFETY: live C string until the next call.
    assert_eq!(unsafe { crate::ffi::cstr::slice(query) }, b"en_US.UTF-8");
}

#[test]
fn localeconv_returns_the_loaded_numbers() {
    let _guard = setup();
    set_global(b"en_US.UTF-8");
    let data = localeconv_impl();
    assert!(!data.is_null());
    // SAFETY: the struct is live and its first two words are the decimal and thousands strings.
    let decimal = unsafe { crate::ffi::cstr::slice((*data).bytes[0] as usize as *const c_char) };
    // SAFETY: as above.
    let thousands = unsafe { crate::ffi::cstr::slice((*data).bytes[1] as usize as *const c_char) };
    assert_eq!(decimal, b".");
    assert_eq!(thousands, b",");
}

#[test]
fn a_newlocale_with_an_empty_name_uses_the_environment() {
    let _guard = setup();
    install_environment(&[(b"LANG", b"en_US.UTF-8")]);
    let object = new_locale(b"");
    assert!(!object.is_null(), "newlocale(\"\") failed");
    // SAFETY: live object from newlocale.
    unsafe { uselocale_impl(object) };
    assert_eq!(unsafe { langinfo(THOUSEP) }, b",");
    // SAFETY: clear the selection before freeing.
    unsafe { uselocale_impl(GLOBAL_SENTINEL as *mut c_void) };
    // SAFETY: no longer selected.
    unsafe { freelocale_impl(object) };
}
