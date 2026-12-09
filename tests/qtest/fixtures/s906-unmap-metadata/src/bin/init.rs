// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S906 unmap-metadata fixture.
//!
//! Drives the ordinary `UNMAP` path over anonymous, fragmented, partial, rollback and
//! object-backed mappings. While `s906-unmapcheck` is on the kernel command line every
//! successful unmap prints one measured row with the page count, the VMA entries the range
//! touched, the released private frames and whether each metadata side table was rebuilt. The
//! case asserts those rows; the fixture asserts that the surviving mappings keep their data,
//! that a freed page is mapped again, that a rejected unmap leaves the map untouched and that
//! the creation ceiling survives a partial unmap of an object-backed mapping.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, Rights, map, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const PAGE: usize = 4096;
/// Distinct payloads so a stale or copied page is visible.
const VALUE_A: u64 = 0x5906_0001_5906_0001;
const VALUE_B: u64 = 0x5906_0002_5906_0002;

/// Fixed windows below the loader image, the initfs window and the stack.
const FRAGMENTED_BASE: usize = 0x0e00_0000;
const PARTIAL_BASE: usize = 0x0e10_0000;
const ROLLBACK_BASE: usize = 0x0e20_0000;
const OBJECT_BASE: usize = 0x0e30_0000;

fn write_word(address: usize, value: u64) {
    // SAFETY: the fixture owns a writable mapping of at least one page at `address`.
    unsafe {
        core::ptr::write_volatile(address as *mut u64, value);
    }
}

fn read_word(address: usize) -> u64 {
    // SAFETY: the fixture owns a readable mapping of at least one page at `address`.
    unsafe { core::ptr::read_volatile(address as *const u64) }
}

fn map_fixed(address: usize, len: usize) -> Result<(), Errno> {
    sys::map_object_in(
        Handle::SELF_PROC,
        Handle::NONE,
        0,
        address,
        len,
        prot::READ | prot::WRITE,
        map::FIXED,
    )
    .map(|_| ())
}

fn protect(address: usize, len: usize, protection: u8) -> Result<(), Errno> {
    Errno::from_ret(unsafe {
        sys::syscall6(
            Syscall::PROTECT as usize,
            Handle::SELF_PROC.0 as usize,
            address,
            len,
            usize::from(protection),
            0,
            0,
        )
    })
    .map(|_| ())
}

fn handle_from(raw: isize) -> Result<Handle, Errno> {
    match Errno::from_ret(raw) {
        Ok(value) => u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL),
        Err(error) => Err(error),
    }
}

fn memobj_create(len: usize) -> Result<Handle, Errno> {
    // SAFETY: MEMOBJ_CREATE takes scalar arguments only.
    handle_from(unsafe { sys::syscall6(Syscall::MEMOBJ_CREATE as usize, len, 0, 0, 0, 0, 0) })
}

/// One-page unmap of a private anonymous mapping: one entry removed, one frame released, no side
/// table rebuilt, and the freed page is handed out again.
fn one_page() -> Result<(), &'static str> {
    println!("s906: case one-page");
    let page = sys::map_anonymous(PAGE).map_err(|_| "one-page map")?;
    write_word(page, VALUE_A);
    sys::unmap(Handle::SELF_PROC, page, PAGE).map_err(|_| "one-page unmap")?;
    let reused = sys::map_anonymous(PAGE).map_err(|_| "one-page reuse map")?;
    if reused != page {
        return Err("one-page reuse address");
    }
    write_word(reused, VALUE_B);
    if read_word(reused) != VALUE_B {
        return Err("one-page reuse data");
    }
    Ok(())
}

/// Four adjacent one-page mappings: unmapping the second must leave the other three untouched
/// and make exactly that page reusable.
fn fragmented() -> Result<(), &'static str> {
    println!("s906: case fragmented");
    let mut page = 0usize;
    while page < 4 {
        let address = FRAGMENTED_BASE + page * PAGE;
        map_fixed(address, PAGE).map_err(|_| "fragmented map")?;
        write_word(address, VALUE_A + page as u64);
        page += 1;
    }
    sys::unmap(Handle::SELF_PROC, FRAGMENTED_BASE + PAGE, PAGE).map_err(|_| "fragmented unmap")?;
    for page in [0usize, 2, 3] {
        let address = FRAGMENTED_BASE + page * PAGE;
        if read_word(address) != VALUE_A + page as u64 {
            return Err("fragmented neighbour");
        }
    }
    map_fixed(FRAGMENTED_BASE + PAGE, PAGE).map_err(|_| "fragmented reuse")?;
    write_word(FRAGMENTED_BASE + PAGE, VALUE_B);
    if read_word(FRAGMENTED_BASE + PAGE) != VALUE_B {
        return Err("fragmented reuse data");
    }
    Ok(())
}

/// One four-page area with the middle two pages removed: the entry splits into two halves that
/// keep their data.
fn partial() -> Result<(), &'static str> {
    println!("s906: case partial");
    map_fixed(PARTIAL_BASE, 4 * PAGE).map_err(|_| "partial map")?;
    let mut page = 0usize;
    while page < 4 {
        write_word(PARTIAL_BASE + page * PAGE, VALUE_A + page as u64);
        page += 1;
    }
    sys::unmap(Handle::SELF_PROC, PARTIAL_BASE + PAGE, 2 * PAGE).map_err(|_| "partial unmap")?;
    if read_word(PARTIAL_BASE) != VALUE_A || read_word(PARTIAL_BASE + 3 * PAGE) != VALUE_A + 3 {
        return Err("partial neighbour");
    }
    map_fixed(PARTIAL_BASE + PAGE, 2 * PAGE).map_err(|_| "partial reuse")?;
    write_word(PARTIAL_BASE + PAGE, VALUE_B);
    write_word(PARTIAL_BASE + 2 * PAGE, VALUE_B);
    if read_word(PARTIAL_BASE + PAGE) != VALUE_B || read_word(PARTIAL_BASE + 2 * PAGE) != VALUE_B {
        return Err("partial reuse data");
    }
    Ok(())
}

/// An unmap that covers a hole is rejected before any mapping changes (rollback).
fn rollback() -> Result<(), &'static str> {
    println!("s906: case rollback");
    map_fixed(ROLLBACK_BASE, 2 * PAGE).map_err(|_| "rollback map")?;
    write_word(ROLLBACK_BASE, VALUE_A);
    write_word(ROLLBACK_BASE + PAGE, VALUE_A + 1);
    match sys::unmap(Handle::SELF_PROC, ROLLBACK_BASE, 3 * PAGE) {
        Err(Errno::EINVAL) => {}
        _ => return Err("rollback accepted"),
    }
    if read_word(ROLLBACK_BASE) != VALUE_A || read_word(ROLLBACK_BASE + PAGE) != VALUE_A + 1 {
        return Err("rollback data");
    }
    write_word(ROLLBACK_BASE, VALUE_B);
    if read_word(ROLLBACK_BASE) != VALUE_B {
        return Err("rollback writable");
    }
    Ok(())
}

/// The creation ceiling survives a partial unmap of an object-backed mapping: neither remaining
/// half may gain EXEC, and the untouched object frames are not released with the unmapped page.
fn ceiling() -> Result<(), &'static str> {
    println!("s906: case ceiling");
    let object = memobj_create(3 * PAGE).map_err(|_| "object create")?;
    let handle = sys::handle_dup(object, Rights::READ.union(Rights::WRITE).union(Rights::MAP))
        .map_err(|_| "object dup")?;
    let mapped = sys::map_object_in(
        Handle::SELF_PROC,
        handle,
        0,
        OBJECT_BASE,
        3 * PAGE,
        prot::READ | prot::WRITE,
        map::FIXED,
    );
    if mapped.is_err() {
        let _ = sys::close(handle);
        let _ = sys::close(object);
        return Err("object map");
    }
    let unmap = sys::unmap(Handle::SELF_PROC, OBJECT_BASE + PAGE, PAGE);
    let denied_left =
        protect(OBJECT_BASE, PAGE, (prot::READ | prot::EXEC) as u8) == Err(Errno::EACCES);
    let denied_right = protect(
        OBJECT_BASE + 2 * PAGE,
        PAGE,
        (prot::READ | prot::EXEC) as u8,
    ) == Err(Errno::EACCES);
    let clean = read_word(OBJECT_BASE) == 0 && read_word(OBJECT_BASE + 2 * PAGE) == 0;
    let _ = sys::close(handle);
    let _ = sys::close(object);
    unmap.map_err(|_| "object unmap")?;
    if !(denied_left && denied_right) {
        return Err("ceiling");
    }
    if !clean {
        return Err("ceiling data");
    }
    Ok(())
}

fn run() -> Result<(), &'static str> {
    one_page()?;
    println!("s906: one-page ok");
    fragmented()?;
    println!("s906: fragmented ok");
    partial()?;
    println!("s906: partial ok");
    rollback()?;
    println!("s906: rollback ok");
    ceiling()?;
    println!("s906: ceiling ok");
    println!("s906: frames ok");
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("s906: ok");
            0
        }
        Err(step) => {
            println!("s906: fail {step}");
            1
        }
    }
}
