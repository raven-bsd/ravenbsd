// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S927 pager-metadata fixture.
//!
//! One guest run creates an ordinary 4 MiB `MEMOBJ_CREATE` and an untouched 1 GiB lazy
//! `MEMOBJ_CREATE` with `memobj::PAGER`. The kernel's `s927: create` rows report the constructor
//! footprint: an ordinary object must carry no pager record, and the lazy object must hold no
//! resident record and no frame slot before first touch. The fixture then supplies two pages and
//! proves the eager frames are released and the supplied bytes map back.
//!
//! `SYSINFO` is the frame census; the qtest pins one vCPU so the eager allocation/release delta is
//! deterministic. The 1 GiB lazy object allocates no data frame, so it is safe for the guest.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls and mapped buffers; every block documents its contract.

use raven_abi::errno::Errno;
use raven_abi::syscall::{SYSINFO, Syscall};
use raven_abi::sysinfo::SysInfo;
use raven_abi::types::{Handle, memobj, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

/// Page size.
const PAGE: usize = 4096;
/// One mebibyte.
const MIB: usize = 1024 * 1024;
/// The ordinary eager object: 1024 resident frames.
const EAGER: usize = 4 * MIB;
/// The lazy pager object: the 1 GiB `MEMOBJ_CREATE` maximum, 262,144 pages.
const LAZY: usize = 1024 * MIB;
/// Word the fixture stores into the eager object.
const EAGER_WORD: u64 = 0x0102_0304_0506_0708;
/// Byte the pager supplies into the first lazy page.
const FIRST_BYTE: u8 = 0x11;
/// Byte the pager supplies into the second lazy page.
const SECOND_BYTE: u8 = 0x22;

static PAGE_A: [u8; PAGE] = [FIRST_BYTE; PAGE];
static PAGE_B: [u8; PAGE] = [SECOND_BYTE; PAGE];

fn fail(step: &str) -> ! {
    println!("s927: failed {step}");
    sys::exit(1)
}

/// Read the kernel frame census.
fn free_pages() -> u64 {
    let mut info = SysInfo {
        cpus_conf: 0,
        cpus_online: 0,
        mem_total_pages: 0,
        mem_free_pages: 0,
        boot_time_ns: 0,
    };
    // SAFETY: `info` is a live record and `SYSINFO` writes exactly that record.
    let raw = unsafe { sys::syscall1(SYSINFO, &mut info as *mut SysInfo as usize) };
    if raw < 0 {
        fail("sysinfo");
    }
    info.mem_free_pages
}

/// Create the ordinary eager object, prove its frames and data, then release it.
fn eager_row() {
    let before = free_pages();
    // SAFETY: MEMOBJ_CREATE takes scalar arguments only.
    let raw = unsafe { sys::syscall2(Syscall::MEMOBJ_CREATE as usize, EAGER, 0) };
    let object = match Errno::from_ret(raw) {
        Ok(value) => Handle(value as u32),
        Err(_) => fail("eager create"),
    };
    let created = free_pages();
    let allocated = before.saturating_sub(created);
    if allocated < (EAGER / PAGE) as u64 {
        fail("eager frames");
    }
    let base = match sys::map_object(object, 0, EAGER, prot::READ | prot::WRITE, false) {
        Ok(base) => base,
        Err(_) => fail("eager map"),
    };
    // SAFETY: the mapping is EAGER bytes, readable and writable, and the object frames are zeroed.
    unsafe {
        if *(base as *const u64) != 0 {
            fail("eager zero");
        }
        *(base as *mut u64) = EAGER_WORD;
        if *(base as *const u64) != EAGER_WORD {
            fail("eager store");
        }
    }
    if sys::unmap(Handle::SELF_PROC, base, EAGER).is_err() {
        fail("eager unmap");
    }
    if sys::handle_close(object).is_err() {
        fail("eager close");
    }
    let released = free_pages();
    if released.saturating_add((EAGER / PAGE) as u64) < before {
        fail("eager release");
    }
    println!(
        "s927: eager ok pages={} allocated={allocated} free-before={before} free-after={released}",
        EAGER / PAGE
    );
}

/// Create the untouched 1 GiB lazy object; the kernel row reports its metadata footprint.
fn lazy_row() -> Handle {
    let before = free_pages();
    // SAFETY: MEMOBJ_CREATE takes scalar arguments only.
    let raw = unsafe { sys::syscall2(Syscall::MEMOBJ_CREATE as usize, LAZY, memobj::PAGER) };
    let object = match Errno::from_ret(raw) {
        Ok(value) => Handle(value as u32),
        Err(_) => fail("lazy create"),
    };
    let after = free_pages();
    println!(
        "s927: lazy ok pages={} free-before={before} free-after={after}",
        LAZY / PAGE
    );
    object
}

/// Supply two pages to the lazy object, map them and prove the supplied bytes came back.
fn supply_row(object: Handle) {
    if sys::pager_supply(object, 0, &PAGE_A).is_err() {
        fail("supply first");
    }
    if sys::pager_supply(object, PAGE, &PAGE_B).is_err() {
        fail("supply second");
    }
    let len = 2 * PAGE;
    let base = match sys::map_object(object, 0, len, prot::READ, false) {
        Ok(base) => base,
        Err(_) => fail("supply map"),
    };
    let mut offset = 0usize;
    while offset < len {
        let expected = if offset < PAGE { FIRST_BYTE } else { SECOND_BYTE };
        // SAFETY: the mapping is `len` readable bytes and `offset` stays inside it.
        if unsafe { *((base + offset) as *const u8) } != expected {
            fail("supply data");
        }
        offset = offset.saturating_add(1);
    }
    if sys::unmap(Handle::SELF_PROC, base, len).is_err() {
        fail("supply unmap");
    }
    if sys::handle_close(object).is_err() {
        fail("supply close");
    }
    println!("s927: supply ok pages=2 data=ok");
    println!("s927: release ok");
}

fn main(_args: raven_rt::Args) -> i32 {
    eager_row();
    let lazy = lazy_row();
    supply_row(lazy);
    0
}
