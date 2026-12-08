// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S882 executable-image runner.
//!
//! A tiny static image whose only observable behaviour is `exit(7)`. The authority fixture maps
//! it from the file bytes and, after the credential transition, rewrites the file through a
//! writable alias; the process must still exit 7 because the sealed executable page is a
//! kernel-owned copy, not the aliased object.

#![no_std]
#![no_main]

use raven_rt::entry;

/// The control word the authority fixture searches for and rewrites through a caller alias.
/// A writable `static mut` keeps it in the file-backed RW data segment.
#[used]
#[unsafe(no_mangle)]
pub static mut S882_DATA: u64 = 0x5338_3832_4441_5441;

const S882_DATA_INIT: u64 = 0x5338_3832_4441_5441;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    // SAFETY: the address of the live static is valid for a volatile aligned read.
    let value = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(S882_DATA)) };
    if value == S882_DATA_INIT { 7 } else { 42 }
}
