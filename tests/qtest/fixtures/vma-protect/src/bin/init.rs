// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S931 VMA-protect fixture.
//!
//! Builds a sparse, gapped VMA table and a few contiguous runs, then protects and unmaps
//! subsets while `s931-vmacheck` is on the kernel command line. Every successful PROTECT prints
//! the page count, the VMA entries the affected-slice walk examined, the entries and bytes of
//! the temporary replacement plan, and the binary predecessor probes. Every successful UNMAP
//! prints the pages, the clipped VMA entries, the released frames and the one remaining
//! page-proportional temporary (the deferred completion list). The fixture also checks that the
//! neighbours keep their data and protection, that a boundary split keeps both outer halves, that
//! a denied whole-range ceiling leaves every page writable, and that an unmap crossing a hole is
//! rejected without changing the map.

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
/// Distinct payloads so a stale, copied or wrongly protected page is visible.
const VALUE_A: u64 = 0x5931_0001_5931_0001;
const VALUE_B: u64 = 0x5931_0002_5931_0002;

/// One hundred and twenty-eight one-page areas with a one-page gap between each.
const SPARSE_BASE: usize = 0x0e00_0000;
const SPARSE_PAGES: usize = 128;
/// Four adjacent one-page areas.
const RANGE_BASE: usize = 0x0e80_0000;
/// One eight-page area for the boundary split.
const SPLIT_BASE: usize = 0x0e90_0000;
/// Two adjacent one-page object areas for the whole-range ceiling.
const CEIL_BASE: usize = 0x0ea0_0000;
/// Two mapped pages followed by a hole for the rollback case.
const ROLLBACK_BASE: usize = 0x0eb0_0000;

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

/// One-page PROTECT inside a 128-entry sparse table: only the one intersecting entry is examined
/// and planned, the neighbours keep their data, and the restored page is writable again.
fn sparse() -> Result<(), &'static str> {
    println!("s931: case sparse");
    let mut index = 0usize;
    while index < SPARSE_PAGES {
        let address = SPARSE_BASE + index * 2 * PAGE;
        map_fixed(address, PAGE).map_err(|_| "sparse map")?;
        write_word(address, VALUE_A + index as u64);
        index += 1;
    }
    let target = SPARSE_BASE + 64 * 2 * PAGE;
    protect(target, PAGE, prot::READ as u8).map_err(|_| "sparse protect")?;
    if read_word(target) != VALUE_A + 64 {
        return Err("sparse data");
    }
    if read_word(SPARSE_BASE + 63 * 2 * PAGE) != VALUE_A + 63 {
        return Err("sparse left neighbour");
    }
    if read_word(SPARSE_BASE + 65 * 2 * PAGE) != VALUE_A + 65 {
        return Err("sparse right neighbour");
    }
    protect(target, PAGE, (prot::READ | prot::WRITE) as u8).map_err(|_| "sparse restore")?;
    write_word(target, VALUE_B);
    if read_word(target) != VALUE_B {
        return Err("sparse restored write");
    }
    Ok(())
}

/// A two-entry sparse-range PROTECT: exactly the two middle entries are examined and planned,
/// the outer entries keep their protection and data.
fn range() -> Result<(), &'static str> {
    println!("s931: case range");
    let mut page = 0usize;
    while page < 4 {
        let address = RANGE_BASE + page * PAGE;
        map_fixed(address, PAGE).map_err(|_| "range map")?;
        write_word(address, VALUE_A + page as u64);
        page += 1;
    }
    protect(RANGE_BASE + PAGE, 2 * PAGE, prot::READ as u8).map_err(|_| "range protect")?;
    if read_word(RANGE_BASE) != VALUE_A || read_word(RANGE_BASE + 3 * PAGE) != VALUE_A + 3 {
        return Err("range outer neighbour");
    }
    if read_word(RANGE_BASE + PAGE) != VALUE_A + 1
        || read_word(RANGE_BASE + 2 * PAGE) != VALUE_A + 2
    {
        return Err("range middle data");
    }
    protect(
        RANGE_BASE + PAGE,
        2 * PAGE,
        (prot::READ | prot::WRITE) as u8,
    )
    .map_err(|_| "range restore")?;
    write_word(RANGE_BASE + PAGE, VALUE_B);
    write_word(RANGE_BASE + 2 * PAGE, VALUE_B);
    if read_word(RANGE_BASE + PAGE) != VALUE_B || read_word(RANGE_BASE + 2 * PAGE) != VALUE_B {
        return Err("range restored write");
    }
    Ok(())
}

/// A PROTECT that splits one eight-page area at both boundaries: one entry is examined and the
/// plan holds the left piece, the protected middle and the right piece.
fn split() -> Result<(), &'static str> {
    println!("s931: case split");
    map_fixed(SPLIT_BASE, 8 * PAGE).map_err(|_| "split map")?;
    let mut page = 0usize;
    while page < 8 {
        write_word(SPLIT_BASE + page * PAGE, VALUE_A + page as u64);
        page += 1;
    }
    protect(SPLIT_BASE + 3 * PAGE, 2 * PAGE, prot::READ as u8).map_err(|_| "split protect")?;
    if read_word(SPLIT_BASE) != VALUE_A || read_word(SPLIT_BASE + 7 * PAGE) != VALUE_A + 7 {
        return Err("split outer data");
    }
    if read_word(SPLIT_BASE + 3 * PAGE) != VALUE_A + 3
        || read_word(SPLIT_BASE + 4 * PAGE) != VALUE_A + 4
    {
        return Err("split middle data");
    }
    protect(
        SPLIT_BASE + 3 * PAGE,
        2 * PAGE,
        (prot::READ | prot::WRITE) as u8,
    )
    .map_err(|_| "split restore")?;
    write_word(SPLIT_BASE + 3 * PAGE, VALUE_B);
    write_word(SPLIT_BASE + 4 * PAGE, VALUE_B);
    if read_word(SPLIT_BASE + 3 * PAGE) != VALUE_B
        || read_word(SPLIT_BASE + 4 * PAGE) != VALUE_B
    {
        return Err("split restored write");
    }
    Ok(())
}

/// One-page UNMAP out of the sparse table: one entry clipped, one frame released, the neighbours
/// untouched and the freed page usable again.
fn unmap_subset() -> Result<(), &'static str> {
    println!("s931: case unmap");
    let target = SPARSE_BASE + 100 * 2 * PAGE;
    if read_word(target) != VALUE_A + 100 {
        return Err("unmap pre-data");
    }
    sys::unmap(Handle::SELF_PROC, target, PAGE).map_err(|_| "unmap subset")?;
    if read_word(SPARSE_BASE + 99 * 2 * PAGE) != VALUE_A + 99 {
        return Err("unmap left neighbour");
    }
    if read_word(SPARSE_BASE + 101 * 2 * PAGE) != VALUE_A + 101 {
        return Err("unmap right neighbour");
    }
    map_fixed(target, PAGE).map_err(|_| "unmap reuse")?;
    write_word(target, VALUE_B);
    if read_word(target) != VALUE_B {
        return Err("unmap reuse data");
    }
    Ok(())
}

/// An unmap that crosses a hole is rejected before any mapping changes.
fn rollback() -> Result<(), &'static str> {
    println!("s931: case rollback");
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

/// A whole-range ceiling denial over two entries leaves both pages writable and unchanged.
fn ceiling() -> Result<(), &'static str> {
    println!("s931: case ceiling");
    let object = memobj_create(2 * PAGE).map_err(|_| "ceiling object")?;
    let handle = sys::handle_dup(object, Rights::READ.union(Rights::WRITE).union(Rights::MAP))
        .map_err(|_| "ceiling dup")?;
    let mut page = 0usize;
    while page < 2 {
        let mapped = sys::map_object_in(
            Handle::SELF_PROC,
            handle,
            0,
            CEIL_BASE + page * PAGE,
            PAGE,
            prot::READ | prot::WRITE,
            map::FIXED,
        );
        if mapped.is_err() {
            let _ = sys::close(handle);
            let _ = sys::close(object);
            return Err("ceiling map");
        }
        page += 1;
    }
    write_word(CEIL_BASE, VALUE_A);
    write_word(CEIL_BASE + PAGE, VALUE_A + 1);
    let denied = protect(CEIL_BASE, 2 * PAGE, (prot::READ | prot::EXEC) as u8)
        == Err(Errno::EACCES);
    let unchanged =
        read_word(CEIL_BASE) == VALUE_A && read_word(CEIL_BASE + PAGE) == VALUE_A + 1;
    write_word(CEIL_BASE, VALUE_B);
    let writable = read_word(CEIL_BASE) == VALUE_B;
    let _ = sys::close(handle);
    let _ = sys::close(object);
    if !(denied && unchanged && writable) {
        return Err("ceiling");
    }
    Ok(())
}

fn run() -> Result<(), &'static str> {
    sparse()?;
    println!("s931: sparse ok");
    range()?;
    println!("s931: range ok");
    split()?;
    println!("s931: split ok");
    unmap_subset()?;
    println!("s931: unmap ok");
    rollback()?;
    println!("s931: rollback ok");
    ceiling()?;
    println!("s931: ceiling ok");
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("s931: ok");
            0
        }
        Err(step) => {
            println!("s931: fail {step}");
            1
        }
    }
}
