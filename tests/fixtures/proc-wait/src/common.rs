// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raw-syscall helpers for the K563 wait/reap fixture.
//!
//! The wait id selectors are the FreeBSD `sys/sys/wait.h` values the kernel and libc use
//! (`P_PID = 0`, `P_PGID = 2`, `P_ALL = 7`); the fixture must speak that contract, not the
//! pre-S713 private numbering.

#![allow(dead_code)]

use core::arch::asm;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, map, prot};

pub const PAGE: usize = 4096;
pub const PROC_FORK: usize = 0x39;
pub const PROC_PID_INFO: usize = 0x3A;
pub const PROC_HANDLE_INFO: usize = 0x3E;
pub const PROC_WAIT_EX: usize = 0x48;
pub const P_PID: usize = 0;
pub const P_PGID: usize = 2;
pub const P_ALL: usize = 7;
pub const WNOHANG: usize = 1;

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub unsafe fn syscall6(
    number: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let result: isize;
    // SAFETY: scalar syscall arguments; the kernel validates handles and pointers.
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

#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub unsafe fn syscall6(
    number: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let result: isize;
    // SAFETY: scalar syscall arguments; the kernel validates handles and pointers.
    unsafe {
        asm!(
            "svc #0",
            in("x8") number,
            inlateout("x0") a0 => result,
            in("x1") a1,
            in("x2") a2,
            in("x3") a3,
            in("x4") a4,
            in("x5") a5,
            options(nostack),
        );
    }
    result
}

pub fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

pub fn read64(address: usize) -> u64 {
    // SAFETY: the fixture owns the shared control mapping.
    unsafe { core::ptr::read_volatile(address as *const u64) }
}

pub fn write64(address: usize, value: u64) {
    // SAFETY: the fixture owns the shared control mapping.
    unsafe {
        core::ptr::write_volatile(address as *mut u64, value);
    }
}

pub fn sleep_ms() {
    let _ = unsafe { syscall6(Syscall::NANOSLEEP as usize, 1_000_000, 0, 0, 0, 0, 0) };
}

pub fn memobj_create(len: usize) -> Result<Handle, Errno> {
    checked(unsafe { syscall6(Syscall::MEMOBJ_CREATE as usize, len, 0, 0, 0, 0, 0) })
        .map(|value| Handle(value as u32))
}

pub fn map_raw(
    process: Handle,
    object: Handle,
    offset: usize,
    address: usize,
    len: usize,
    flags: usize,
) -> Result<usize, Errno> {
    checked(unsafe {
        syscall6(
            Syscall::MAP as usize,
            process.0 as usize,
            object.0 as usize,
            offset,
            address,
            len,
            flags,
        )
    })
}

pub fn proc_fork(source: Handle) -> Result<Handle, Errno> {
    checked(unsafe { syscall6(PROC_FORK, source.0 as usize, 0, 0, 0, 0, 0) })
        .map(|value| Handle(value as u32))
}

pub fn thread_create(
    process: Handle,
    entry: usize,
    stack_top: usize,
    arg: usize,
) -> Result<Handle, Errno> {
    checked(unsafe {
        syscall6(
            Syscall::THREAD_CREATE as usize,
            process.0 as usize,
            entry,
            stack_top,
            arg,
            0,
            0,
        )
    })
    .map(|value| Handle(value as u32))
}

pub fn handle_info(handle: Handle) -> Result<usize, Errno> {
    checked(unsafe { syscall6(PROC_HANDLE_INFO, handle.0 as usize, 0, 0, 0, 0, 0) })
}

pub fn wait_ex(idtype: usize, id: i32, options: usize, status: &mut i32) -> Result<usize, Errno> {
    checked(unsafe {
        syscall6(
            PROC_WAIT_EX,
            idtype,
            id as isize as usize,
            options,
            status as *mut i32 as usize,
            0,
            0,
        )
    })
}

pub fn pid_info(pid: i32) -> Result<[u64; 8], Errno> {
    let mut values = [0u64; 8];
    // SAFETY: PROC_PID_INFO writes eight u64 identity words to the live caller-owned array.
    checked(unsafe {
        syscall6(
            PROC_PID_INFO,
            pid as isize as usize,
            values.as_mut_ptr() as usize,
            values.len(),
            0,
            0,
            0,
        )
    })?;
    Ok(values)
}

pub fn stack_top() -> usize {
    let anchor = 0u64;
    (&anchor as *const u64 as usize) & !0xf
}

pub fn control_page() -> Option<usize> {
    let control = memobj_create(PAGE).ok()?;
    map_raw(
        Handle::SELF_PROC,
        control,
        0,
        0x4000_0000,
        PAGE,
        map::pack(prot::READ | prot::WRITE, map::FIXED | map::SHARED),
    )
    .ok()?;
    Some(0x4000_0000)
}
