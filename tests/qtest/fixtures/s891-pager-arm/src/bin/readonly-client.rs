// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VF-14: a read from a cold, read-only private pager mapping must queue PageIn, not be
//! classified as a write against the VMA.
//!
//! The server's `object` page is supplied by the pager. The mapping is `PROT_READ` and private;
//! the volatile load is the first access. On a kernel that reports the data abort as a write,
//! `resolve_fault` rejects the read-only VMA before it can queue PageIn and the process dies.

#![no_std]
#![no_main]

use raven_abi::types::prot;
use raven_rt::entry;
use raven_rt::println;
use raven_s891_pager::{O_READ, PAGE, fail, map_object, open};

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    let path = match args.get(1) {
        Some(path) => path,
        None => fail("readonly path"),
    };
    let object = match open(path, O_READ) {
        Ok(object) => object,
        Err(_) => fail("readonly open"),
    };
    let address = match map_object(object, 0, PAGE, prot::READ, false) {
        Ok(address) => address,
        Err(_) => fail("readonly map"),
    };
    // SAFETY: `address` is a one-page readable mapping of the pager object. The read is volatile
    // so the compiler cannot fold it away or reorder it before the mapping.
    let value = unsafe { core::ptr::read_volatile(address as *const u8) };
    println!("s891: readonly client ok value={value}");
    0
}
