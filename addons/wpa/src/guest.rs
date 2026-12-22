// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Private donor allocator and OS services in a no_std driver process.
extern crate alloc;
use alloc::alloc::{Layout, alloc, dealloc};
use core::ptr;
use raven_abi::types::clock;
use zeroize::Zeroize;

const HEADER: usize = 16;
#[unsafe(no_mangle)]
extern "C" fn rsn_malloc(n: usize) -> *mut u8 {
    let Ok(layout) = Layout::from_size_align(n.saturating_add(HEADER), HEADER) else {
        return ptr::null_mut();
    };
    // SAFETY: nonzero aligned layout; reserve the first 16 bytes for free.
    unsafe {
        let p = alloc(layout);
        if p.is_null() {
            return p;
        }
        p.cast::<usize>().write(layout.size());
        p.add(HEADER)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rsn_free(p: *mut u8) {
    if !p.is_null() {
        // SAFETY: only rsn_malloc pointers are passed by the guest glue.
        unsafe {
            let base = p.sub(HEADER);
            let n = base.cast::<usize>().read();
            core::slice::from_raw_parts_mut(base, n).zeroize();
            dealloc(base, Layout::from_size_align_unchecked(n, HEADER));
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn rsn_abort() -> ! {
    raven_rt::sys::exit(1)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rsn_now(relative: i32, sec: *mut i64, usec: *mut i64) -> i32 {
    let id = if relative != 0 {
        clock::MONOTONIC
    } else {
        clock::REALTIME
    };
    let Ok(t) = raven_rt::clock_get(id) else {
        return -1;
    };
    // SAFETY: pointers designate the guest os_reltime fields.
    unsafe {
        sec.write(t.tv_sec);
        usec.write(t.tv_nsec / 1000);
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn os_get_random(p: *mut u8, n: usize) -> i32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: donor supplies a live writable buffer of n bytes.
    let out = unsafe { core::slice::from_raw_parts_mut(p, n) };
    if raven_rt::sys::getrandom_nonblock(out) == Ok(n) {
        0
    } else {
        -1
    }
}
