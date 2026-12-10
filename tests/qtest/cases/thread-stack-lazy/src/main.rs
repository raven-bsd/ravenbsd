// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S975 pthread-stack demand-zero fixture.
//!
//! The program performs the exact mapping sequence the production `SysKernel::map` uses for a
//! default 8 MiB pthread stack: a page-aligned `PROT_NONE` anonymous reservation covering the
//! 4 KiB guard and the stack body, then `PROTECT` read/write on the body. Neither step may commit
//! a physical frame. The first touched stack page commits exactly one, and the guard still
//! rejects a kernel user copy with `EFAULT`.
//!
//! `SYSINFO` supplies the frame census; the qtest pins one vCPU so the deltas are deterministic.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls and mapped user memory; every block documents its contract.

use raven_abi::errno::Errno;
use raven_abi::syscall::{SYSINFO, Syscall};
use raven_abi::sysinfo::SysInfo;
use raven_abi::types::{Handle, map, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

/// Page size.
const PAGE: usize = 4096;
/// Default pthread stack body (raven-libc-thread `DEFAULT_STACK_SIZE`).
const STACK_BODY: usize = 8 * 1024 * 1024;
/// Default guard size (raven-libc-thread `DEFAULT_GUARD_SIZE`).
const GUARD: usize = PAGE;
/// The reservation covers the guard plus the body.
const RESERVATION: usize = GUARD + STACK_BODY;
/// `PROTECT` is a raw syscall number in the kernel, not a `raven_abi::syscall` variant.
const PROTECT: usize = 0x42;

fn fail(step: &str) -> ! {
    println!("s975: failed {step}");
    sys::exit(1)
}

fn sysinfo() -> SysInfo {
    let mut info = SysInfo {
        cpus_conf: 0,
        cpus_online: 0,
        mem_total_pages: 0,
        mem_free_pages: 0,
        boot_time_ns: 0,
    };
    // SAFETY: `info` is a live 32-byte record and `SYSINFO` writes exactly that record.
    let raw = unsafe { sys::syscall1(SYSINFO, &mut info as *mut SysInfo as usize) };
    if raw < 0 {
        fail("sysinfo");
    }
    info
}

/// Map an anonymous range with an explicit protection mask.
fn map(len: usize, protection: usize) -> usize {
    // SAFETY: `MAP` takes scalar arguments only; the kernel validates the range and flags.
    let raw = unsafe {
        sys::syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::NONE.0 as usize,
            0,
            0,
            len,
            map::pack(protection, 0),
        )
    };
    match Errno::from_ret(raw) {
        Ok(address) => address,
        Err(_) => fail("map"),
    }
}

fn protect(address: usize, len: usize, protection: usize) {
    // SAFETY: `PROTECT` takes scalar arguments only; the range belongs to this process.
    let raw = unsafe {
        sys::syscall4(
            PROTECT,
            Handle::SELF_PROC.0 as usize,
            address,
            len,
            protection,
        )
    };
    if raw < 0 {
        fail("protect");
    }
}

fn unmap(address: usize, len: usize) {
    if sys::unmap(Handle::SELF_PROC, address, len).is_err() {
        fail("unmap");
    }
}

/// Write one byte into the stack page `pages` below the top.
fn touch_page(base: usize, pages: usize) {
    let address = base
        .saturating_add(RESERVATION)
        .saturating_sub(pages.saturating_mul(PAGE));
    // SAFETY: `address` is inside the body, made read/write by `PROTECT` above.
    unsafe {
        core::ptr::write_volatile(address as *mut u8, 0x5a);
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    println!("s975: start");
    let free_before = sysinfo().mem_free_pages;

    // The guard and the body are reserved with no access, exactly as `SysKernel::map` does.
    let base = map(RESERVATION, 0);
    let free_reserved = sysinfo().mem_free_pages;
    let committed = free_before.saturating_sub(free_reserved);
    println!(
        "s975: reserve len={RESERVATION} pages={} free-before={free_before} free-after={free_reserved} committed={committed}",
        RESERVATION / PAGE
    );
    if committed != 0 {
        fail("reserve committed frames");
    }

    // Turning the body read/write must not back it: the pages stay demand-zero.
    protect(
        base.saturating_add(GUARD),
        STACK_BODY,
        prot::READ | prot::WRITE,
    );
    let free_protected = sysinfo().mem_free_pages;
    let after_protect = free_reserved.saturating_sub(free_protected);
    println!("s975: protect ok free={free_protected} committed={after_protect}");
    if after_protect != 0 {
        fail("protect committed frames");
    }

    // The first touched stack page faults in one zero-filled data frame plus the new page-table
    // levels (at most three on x86-64). Each additional touched page in the same 2 MiB region
    // commits exactly one data frame; untouched pages commit nothing.
    touch_page(base, 1);
    let free_first = sysinfo().mem_free_pages;
    let first = free_protected.saturating_sub(free_first);
    touch_page(base, 2);
    let free_second = sysinfo().mem_free_pages;
    let marginal = free_first.saturating_sub(free_second);
    touch_page(base, 3);
    let free_third = sysinfo().mem_free_pages;
    let next = free_second.saturating_sub(free_third);
    println!("s975: touch ok first={first} marginal={marginal} next={next} free={free_third}");
    if first > 4 || marginal != 1 || next != 1 {
        fail("touch did not commit per-page frames");
    }

    // The guard page is still supervisor-only: a kernel user copy must fail without faulting.
    // SAFETY: `DEBUG_WRITE` reads the caller range through usercopy; the guard is mapped but
    // supervisor-only, so the probe returns EFAULT.
    let probe = unsafe { sys::syscall2(Syscall::DEBUG_WRITE as usize, base, 4) };
    if probe != -(Errno::EFAULT.0 as isize) {
        fail("guard usercopy");
    }
    println!("s975: guard ok");

    unmap(base, RESERVATION);
    println!("s975: unmap ok");
    0
}
