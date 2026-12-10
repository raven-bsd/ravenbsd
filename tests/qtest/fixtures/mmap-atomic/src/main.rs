// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S973 MAP_FIXED replacement, page-length and replacement-validation qtest fixture.
//!
//! The fixture drives the public libc `mmap`/`munmap`/`mprotect` entries over the live kernel
//! and the raw `MAP`/`REPLACE` contract. A failed fixed replacement must leave the previous
//! mapping readable, the public byte length must cover the whole page range, and the kernel
//! must refuse a `REPLACE` over a real mapping without changing it.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // libc C entry points and fixture buffers; every call follows the C contract.

use core::arch::asm;
use core::ffi::{c_int, c_void};

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, map, prot};
use raven_libc_abi::mman;
use raven_rt::entry;
use raven_rt::println;

entry!(main);

const PAGE: usize = 4096;
const BASE: usize = 0x6100_0000;
const MARK: u64 = 0x5973_0000_0000_0001;
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

unsafe extern "C" {
    fn mmap(
        addr: *mut c_void,
        len: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn mprotect(addr: *mut c_void, len: usize, protection: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
}

#[cfg(target_arch = "x86_64")]
unsafe fn syscall6(
    number: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let result: isize;
    // SAFETY: scalar syscall arguments; the kernel validates the handles and user range.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => result,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            in("r8") a4,
            in("r9") a5,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    result
}

fn raw_map(
    address: usize,
    len: usize,
    protection: usize,
    flags: usize,
) -> Result<usize, Errno> {
    // SAFETY: scalar syscall arguments; the kernel validates the handles and user range.
    let raw = unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::NONE.0 as usize,
            0,
            address,
            len,
            map::pack(protection, flags),
        )
    };
    if raw < 0 {
        Err(Errno(raw.unsigned_abs() as u16))
    } else {
        Ok(raw as usize)
    }
}

fn fixed_anonymous(address: usize, len: usize) -> Result<(), &'static str> {
    let mapped = unsafe {
        mmap(
            address as *mut c_void,
            len,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_PRIVATE | mman::MAP_ANONYMOUS | mman::MAP_FIXED,
            -1,
            0,
        )
    };
    if mapped == address as *mut c_void {
        Ok(())
    } else {
        Err("fixed anonymous map")
    }
}

fn read64(address: usize) -> u64 {
    // SAFETY: the caller only reads a page the fixture currently maps readable.
    unsafe { core::ptr::read_volatile(address as *const u64) }
}

fn write64(address: usize, value: u64) {
    // SAFETY: the caller only writes a page the fixture currently maps writable.
    unsafe {
        core::ptr::write_volatile(address as *mut u64, value);
    }
}

fn run() -> Result<(), &'static str> {
    // A failed fixed replacement must leave the old mapping readable.
    fixed_anonymous(BASE, PAGE)?;
    write64(BASE, MARK);
    let failed = unsafe {
        mmap(
            BASE as *mut c_void,
            PAGE,
            mman::PROT_READ,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            9999,
            0,
        )
    };
    if failed != MAP_FAILED {
        return Err("bad descriptor accepted");
    }
    // SAFETY: libc published the failing call's errno for this thread.
    if unsafe { *__errno_location() } != c_int::from(Errno::EBADF.0) {
        return Err("bad descriptor errno");
    }
    if read64(BASE) != MARK {
        return Err("previous mapping lost");
    }
    println!("mmap-atomic: replace-failure-keeps-mapping ok");

    // The public length covers the whole page: munmap must release it, then a NOREPLACE map of
    // the same range proves the range is free.
    let unmap_address = BASE + 0x1_0000;
    fixed_anonymous(unmap_address, PAGE)?;
    if unsafe { munmap(unmap_address as *mut c_void, PAGE - 1) } != 0 {
        return Err("munmap partial page");
    }
    raw_map(
        unmap_address,
        PAGE,
        prot::READ | prot::WRITE,
        map::FIXED,
    )
    .map_err(|_| "munmap did not release the full page")?;
    println!("mmap-atomic: munmap-length ok");

    // mprotect uses the same page range as the kernel commit.
    let protect_address = BASE + 0x2_0000;
    fixed_anonymous(protect_address, PAGE)?;
    if unsafe {
        mprotect(
            protect_address as *mut c_void,
            PAGE - 1,
            mman::PROT_READ | mman::PROT_WRITE,
        )
    } != 0
    {
        return Err("mprotect partial page");
    }
    println!("mmap-atomic: mprotect-length ok");

    // The kernel REPLACE keeps its CR-24 validation: a real mapping is refused before commit.
    let replace_address = BASE + 0x3_0000;
    fixed_anonymous(replace_address, PAGE)?;
    write64(replace_address, MARK);
    match raw_map(
        replace_address,
        PAGE,
        prot::READ,
        map::FIXED | map::REPLACE,
    ) {
        Err(Errno::EEXIST) => {}
        _ => return Err("replace over a real mapping was not refused"),
    }
    if read64(replace_address) != MARK {
        return Err("refused replace changed the mapping");
    }
    println!("mmap-atomic: replace-validates-before-commit ok");
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("mmap-atomic: ok");
            0
        }
        Err(message) => {
            println!("mmap-atomic: fail {}", message);
            1
        }
    }
}
