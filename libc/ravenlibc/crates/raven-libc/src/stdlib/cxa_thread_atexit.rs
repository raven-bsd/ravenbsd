// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2016 Mahdi Mokhtari <mokhi64@gmail.com>
// Copyright (c) 2016, 2017 The FreeBSD Foundation
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: transpiled from freebsd:lib/libc/stdlib/cxa_thread_atexit.c and
// cxa_thread_atexit_impl.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
// (file revision tags: $FreeBSD$)
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
// ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED. IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
// OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
// HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
// LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
// OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
// SUCH DAMAGE.

//! The C++ `thread_local` destructors: `__cxa_thread_atexit` and
//! `__cxa_thread_atexit_impl`.
//!
//! The donor keeps a `_Thread_local` list per thread. Raven stores the list pointer in a
//! pthread key: the key destructor is the thread-exit callback, and `exit(3)` calls
//! [`thread_call_dtors`] for the calling thread before the process table. The list type, the
//! LIFO order and the DSO word are the `raven-libc-stdlib` seam's; this file owns the
//! process key, the allocation and the two C entry points.
//!
//! Divergence from the donor: FreeBSD checks `_rtld_addr_phdr` before calling a destructor so
//! one from an unloaded DSO is skipped. The loader table has no address lookup operation yet;
//! the DSO word is retained in the entry for that callback. No other behaviour differs.

use alloc::boxed::Box;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicI32, Ordering};

use raven_libc_abi::errno::Errno;
use raven_libc_stdlib::exit::ThreadAtexit;
use raven_libc_thread::raw::SysKernel;
use raven_libc_thread::thread::tsd;

use super::exit_registry::{NoDso, cxa_entry, run_thread_atexit, status};

/// The donor's `CXA_DTORS_ITERATIONS`: destructors that register more destructors run at most
/// four rounds, then the remainder is dropped without a call.
const ITERATIONS: usize = 4;

/// The key, or -1 before it is created. A pthread key value is non-negative.
static KEY: AtomicI32 = AtomicI32::new(-1);

/// The pthread-key destructor: the TSD slot value is the list pointer.
extern "C" fn key_destructor(value: *mut c_void) {
    run_thread_atexit(value);
}

/// The process-wide key, created once.
fn key() -> Result<u32, Errno> {
    let current = KEY.load(Ordering::Acquire);
    if current >= 0 {
        return Ok(current as u32);
    }
    let created = tsd::key_create(&SysKernel, Some(key_destructor))?;
    match KEY.compare_exchange(-1, created as i32, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => Ok(created),
        Err(existing) => {
            // Another thread created the key first; release this unused slot.
            tsd::key_delete(&SysKernel, created);
            Ok(existing as u32)
        }
    }
}

/// Register one thread-local destructor in the calling thread's list.
fn register(
    handler: Option<extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    dso: *mut c_void,
) -> Result<(), Errno> {
    let key = key()?;
    let existing = tsd::getspecific(&SysKernel, key);
    let (list, created) = if existing == 0 {
        let fresh = Box::into_raw(Box::new(ThreadAtexit::new()));
        (fresh, true)
    } else {
        (existing as *mut ThreadAtexit, false)
    };
    let mut refs = NoDso;
    // SAFETY: the pointer is either freshly allocated or the live list in this thread's own
    // TSD slot; a TSD slot is per-thread and only this thread mutates it.
    let result = unsafe { &mut *list }.push(cxa_entry(handler, arg, dso), &mut refs);
    if created {
        if result.is_err() {
            // SAFETY: the fresh list was never published in the TSD slot.
            drop(unsafe { Box::from_raw(list) });
            return result;
        }
        if let Err(error) = tsd::setspecific(&SysKernel, key, list as usize) {
            // SAFETY: the publish failed, so the fresh list is still unreachable.
            drop(unsafe { Box::from_raw(list) });
            return Err(error);
        }
    }
    result
}

/// Release a thread destructor list without calling it (the donor's iteration-cap case).
fn discard(list: *mut c_void) {
    if list.is_null() {
        return;
    }
    // SAFETY: the pointer came from the cleared TSD slot and is owned by this thread.
    drop(unsafe { Box::from_raw(list.cast::<ThreadAtexit>()) });
}

/// Run the calling thread's list from `exit(3)`.
pub(crate) fn thread_call_dtors() {
    let Ok(key) = key() else {
        // A key creation failure means no thread destructor was ever registered.
        return;
    };
    for _round in 0..ITERATIONS {
        let value = tsd::getspecific(&SysKernel, key);
        if value == 0 {
            return;
        }
        if tsd::setspecific(&SysKernel, key, 0).is_err() {
            return;
        }
        run_thread_atexit(value as *mut c_void);
    }
    let remaining = tsd::getspecific(&SysKernel, key);
    if remaining != 0 && tsd::setspecific(&SysKernel, key, 0).is_ok() {
        discard(remaining as *mut c_void);
    }
}

/// The C++ thread-local destructor registration (`__cxa_thread_atexit`, FreeBSD ABI).
#[unsafe(no_mangle)]
pub extern "C" fn __cxa_thread_atexit(
    handler: Option<extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    dso: *mut c_void,
) -> c_int {
    status(register(handler, arg, dso))
}

/// The C++ thread-local destructor registration (`__cxa_thread_atexit_impl`, glibc ABI).
#[unsafe(no_mangle)]
pub extern "C" fn __cxa_thread_atexit_impl(
    handler: Option<extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    dso: *mut c_void,
) -> c_int {
    status(register(handler, arg, dso))
}
