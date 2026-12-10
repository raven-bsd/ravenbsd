// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S897 verified initfs subrange consumer fixture.
//!
//! The process is both a full-archive consumer (`map_initfs`) and a small-entry consumer: it maps
//! one page of the verified witness, checks the bytes against the archive, proves the private COW
//! copy never mutates the immutable archive, and proves an out-of-payload request is refused.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, prot};
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const PAGE: usize = 4096;
const SMALL_PATH: &str = "/s897.txt";

fn fail(message: &str) -> i32 {
    println!("s897: fail {message}");
    1
}

/// Round `len` up to the mapping granularity.
fn page_align(len: usize) -> Option<usize> {
    len.checked_add(PAGE - 1).map(|value| value & !(PAGE - 1))
}

fn main(_args: raven_rt::Args) -> i32 {
    let image = match sys::map_initfs() {
        Ok(image) => image,
        Err(error) => {
            println!("s897: full map errno={}", error.0);
            return 1;
        }
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(error) => {
            println!("s897: parse {error:?}");
            return 1;
        }
    };
    println!("s897: full len={} entries={}", image.len(), initfs.len());

    let Some(entry) = initfs.get(SMALL_PATH) else {
        return fail("small entry missing");
    };
    if entry.data.is_empty() || entry.data.len() > PAGE {
        return fail("small entry size");
    }
    let Some(len) = page_align(entry.data.len()) else {
        return fail("small entry align");
    };
    let Ok(offset) = usize::try_from(entry.data_offset) else {
        return fail("small entry offset");
    };

    let read_only = match sys::map_initfs_subrange(offset, len, prot::READ as usize) {
        Ok(address) => address,
        Err(error) => {
            println!("s897: subrange errno={}", error.0);
            return 1;
        }
    };
    // SAFETY: the kernel mapped one read-only page at `read_only` covering the entry bytes.
    let mapped = unsafe { core::slice::from_raw_parts(read_only as *const u8, entry.data.len()) };
    if mapped != entry.data {
        return fail("subrange bytes");
    }
    println!(
        "s897: subrange offset={offset} len={len} bytes={}",
        entry.data.len()
    );

    let cow = match sys::map_initfs_subrange(offset, len, (prot::READ | prot::WRITE) as usize) {
        Ok(address) => address,
        Err(error) => {
            println!("s897: cow map errno={}", error.0);
            return 1;
        }
    };
    let original = entry.data[0];
    // SAFETY: the kernel mapped one writable page at `cow`; the store faults a private COW copy.
    unsafe {
        core::ptr::write_volatile(cow as *mut u8, original ^ 0xFF);
    }
    // SAFETY: the same private page is readable.
    let private = unsafe { core::ptr::read_volatile(cow as *const u8) };
    if private != original ^ 0xFF {
        return fail("cow copy");
    }
    if image[offset] != original {
        return fail("archive mutated");
    }
    if mapped[0] != original {
        return fail("read-only mapping mutated");
    }
    println!("s897: cow ok");

    match sys::map_initfs_subrange(image.len(), PAGE, prot::READ as usize) {
        Err(Errno::EINVAL) => {}
        Ok(_) => return fail("out-of-range accepted"),
        Err(error) => {
            println!("s897: out-of-range errno={}", error.0);
            return fail("out-of-range errno");
        }
    }
    match sys::map_initfs_subrange(image.len() - PAGE, 2 * PAGE, prot::READ as usize) {
        Err(Errno::EINVAL) => {}
        Ok(_) => return fail("overflow range accepted"),
        Err(error) => {
            println!("s897: overflow errno={}", error.0);
            return fail("overflow errno");
        }
    }
    println!("s897: invalid rejected");

    let _ = sys::unmap(Handle::SELF_PROC, read_only, len);
    let _ = sys::unmap(Handle::SELF_PROC, cow, len);
    println!("s897: ok");
    0
}
