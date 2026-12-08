// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S882 disposable child: report the process identity the allocator uses, then trigger the
//! hardened invalid-free diagnosis. The child must terminate, never return from `free`.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // the C ABI calls are the subject of the test.

use core::ffi::c_void;

use raven_rt::entry;
use raven_rt::println;

entry!(main);

unsafe extern "C" {
    fn free(pointer: *mut c_void);
    fn getpid() -> i32;
}

fn main(_args: raven_rt::Args) -> i32 {
    // SAFETY: getpid takes no arguments.
    let pid = unsafe { getpid() };
    println!("s882-malloc-select: child pid={pid}");
    // SAFETY: the pointer is deliberately invalid; the hardened allocator must diagnose it.
    unsafe { free(0xdead_beef as *mut c_void) };
    println!("s882-malloc-select: fail invalid free survived");
    1
}
