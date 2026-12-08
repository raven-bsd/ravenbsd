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
/// The forged auxv values the fixture writes; the kernel must rewrite them.
const FORGED: usize = 0xdead_beef;
const AT_PHDR: usize = 3;
const AT_PHNUM: usize = 5;
const AT_ENTRY: usize = 9;
const AT_SECURE: usize = 23;

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    // The credential boundary must publish a secure state and the parsed image pointers even
    // when the constructor's stack says otherwise.
    let trusted = args.auxv(AT_SECURE) == Some(1)
        && args.auxv(AT_PHDR).is_some_and(|value| value != FORGED)
        && args.auxv(AT_ENTRY).is_some_and(|value| value != FORGED)
        && args.auxv(AT_PHNUM).is_some_and(|value| value != 0xffff);
    // SAFETY: the address of the live static is valid for a volatile aligned read.
    let value = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(S882_DATA)) };
    if trusted && value == S882_DATA_INIT { 7 } else { 42 }
}
