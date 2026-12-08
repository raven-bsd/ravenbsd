// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S882 protection-authority fixture.
//!
//! A memory object never grants more protection than it authorized when mapped:
//!
//! * a read-only mapping of an object without `Rights::EXEC` cannot be narrowed to RX by
//!   `PROTECT`; the denial leaves the mapping readable;
//! * an EXEC-capable object (the initfs) can be narrowed to RX, while W^X still rejects RWX;
//! * a `PROTECT` that spans two VMAs with different ceilings is rejected as a whole and leaves
//!   both mappings unchanged;
//! * the ceiling is copied by `PROC_FORK`, so the child denies the same transition and allows
//!   the writable-to-RX transition it was authorized for.

#![no_std]
#![no_main]

use core::arch::asm;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, map, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const PAGE: usize = 4096;

const RESTRICTED_ADDR: usize = 0x6000_0000;
const MIXED_A_ADDR: usize = 0x6010_0000;
const MIXED_B_ADDR: usize = 0x6010_2000;
const FORK_RESTRICTED_ADDR: usize = 0x6020_0000;
const FORK_WRITABLE_ADDR: usize = 0x6020_1000;
const CONTROL_ADDR: usize = 0x6030_0000;

/// Shared control word the forked child writes its per-check result into.
const CHILD_STATUS: usize = 1;
const CHILD_DENIED_EXEC: u32 = 1;
const CHILD_ALLOWED_RX: u32 = 2;
const CHILD_DENIED_AGAIN: u32 = 4;

/// Raw `proc_fork(src, flags) -> Handle` number (the ABI crate is reviewer-owned).
const PROC_FORK: usize = 0x39;

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .text
    .global s882_child_entry
    .type s882_child_entry, @function
s882_child_entry:
    call s882_child_body
    mov edi, eax
    mov eax, 0x21
    syscall
    ud2
    .size s882_child_entry, . - s882_child_entry
"#
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
    .section .text
    .global s882_child_entry
    .type s882_child_entry, %function
s882_child_entry:
    bl s882_child_body
    mov x8, #0x21
    svc #0
1:
    b 1b
    .size s882_child_entry, . - s882_child_entry
"#
);

unsafe extern "C" {
    fn s882_child_entry();
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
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

fn read32(address: usize) -> u32 {
    // SAFETY: the fixture owns the mapping for the duration.
    unsafe { core::ptr::read_volatile(address as *const u32) }
}

fn write32(address: usize, value: u32) {
    // SAFETY: the fixture owns the mapping for the duration.
    unsafe {
        core::ptr::write_volatile(address as *mut u32, value);
    }
}

fn handle_from(raw: isize) -> Result<Handle, Errno> {
    match Errno::from_ret(raw) {
        Ok(value) => u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL),
        Err(error) => Err(error),
    }
}

fn memobj_create(len: usize) -> Result<Handle, Errno> {
    // SAFETY: MEMOBJ_CREATE takes scalar arguments only.
    handle_from(unsafe { syscall6(Syscall::MEMOBJ_CREATE as usize, len, 0, 0, 0, 0, 0) })
}

fn map_raw(
    process: Handle,
    object: Handle,
    offset: usize,
    address: usize,
    len: usize,
    flags: usize,
) -> Result<usize, Errno> {
    // SAFETY: MAP takes scalar arguments only; the kernel validates the handle and range.
    Errno::from_ret(unsafe {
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

fn protect_raw(
    process: Handle,
    address: usize,
    len: usize,
    protection: u8,
) -> Result<(), Errno> {
    // SAFETY: PROTECT takes scalar arguments only; the kernel validates the handle, range and bits.
    Errno::from_ret(unsafe {
        syscall6(
            Syscall::PROTECT as usize,
            process.0 as usize,
            address,
            len,
            usize::from(protection),
            0,
            0,
        )
    })
    .map(|_| ())
}

fn proc_fork(source: Handle, flags: usize) -> Result<Handle, Errno> {
    // SAFETY: PROC_FORK takes scalar arguments only.
    handle_from(unsafe { syscall6(PROC_FORK, source.0 as usize, flags, 0, 0, 0, 0) })
}

fn thread_create(
    process: Handle,
    entry: usize,
    stack_top: usize,
    arg: usize,
) -> Result<Handle, Errno> {
    // SAFETY: THREAD_CREATE takes scalar arguments only; the kernel validates the process, entry
    // and stack.
    handle_from(unsafe {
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
}

fn proc_wait(process: Handle, code: &mut i32) -> Result<(), Errno> {
    // SAFETY: PROC_WAIT reads the scalar handle and writes one status word to the live `code`
    // pointer for the duration of the call.
    Errno::from_ret(unsafe {
        syscall6(
            Syscall::PROC_WAIT as usize,
            process.0 as usize,
            code as *mut i32 as usize,
            0,
            0,
            0,
            0,
        )
    })
    .map(|_| ())
}

fn close(handle: Handle) -> Result<(), Errno> {
    // SAFETY: HANDLE_CLOSE takes a scalar handle only.
    Errno::from_ret(unsafe {
        syscall6(
            Syscall::HANDLE_CLOSE as usize,
            handle.0 as usize,
            0,
            0,
            0,
            0,
            0,
        )
    })
    .map(|_| ())
}

fn rx() -> u8 {
    (prot::READ | prot::EXEC) as u8
}

fn rw() -> u8 {
    (prot::READ | prot::WRITE) as u8
}

fn readonly() -> u8 {
    prot::READ as u8
}

/// Child thread body: the inherited ceilings decide both transitions.
#[unsafe(no_mangle)]
pub extern "C" fn s882_child_body() -> i32 {
    let mut status = 0u32;
    if protect_raw(Handle::SELF_PROC, FORK_RESTRICTED_ADDR, PAGE, rx()) == Err(Errno::EACCES) {
        status |= CHILD_DENIED_EXEC;
    }
    if protect_raw(Handle::SELF_PROC, FORK_WRITABLE_ADDR, PAGE, rx()) == Ok(()) {
        status |= CHILD_ALLOWED_RX;
    }
    if protect_raw(Handle::SELF_PROC, FORK_RESTRICTED_ADDR, PAGE, rx()) == Err(Errno::EACCES) {
        status |= CHILD_DENIED_AGAIN;
    }
    write32(CONTROL_ADDR + CHILD_STATUS, status);
    0
}

fn stack_top() -> usize {
    let anchor = 0u64;
    (&anchor as *const u64 as usize) & !0xf
}

/// R01: a read-only mapping of an object without `EXEC` cannot gain execution.
fn restricted() -> Result<bool, Errno> {
    let object = memobj_create(PAGE)?;
    map_raw(
        Handle::SELF_PROC,
        object,
        0,
        RESTRICTED_ADDR,
        PAGE,
        map::pack(readonly() as usize, map::FIXED),
    )?;
    let denied = protect_raw(Handle::SELF_PROC, RESTRICTED_ADDR, PAGE, rx())
        == Err(Errno::EACCES);
    let write_denied = protect_raw(Handle::SELF_PROC, RESTRICTED_ADDR, PAGE, rw())
        == Err(Errno::EACCES);
    let unchanged = read32(RESTRICTED_ADDR) == 0
        && protect_raw(Handle::SELF_PROC, RESTRICTED_ADDR, PAGE, readonly()).is_ok();
    close(object)?;
    println!(
        "s882-protect: restricted deny={} write-deny={} unchanged={}",
        u8::from(denied),
        u8::from(write_denied),
        u8::from(unchanged)
    );
    Ok(denied && write_denied && unchanged)
}

/// R02: the EXEC-capable initfs narrows to RX; W^X still rejects RWX.
fn authorized() -> Result<bool, Errno> {
    let image = sys::map_initfs()?;
    let len = image.len();
    if len == 0 || !len.is_multiple_of(PAGE) {
        return Ok(false);
    }
    let rx_ok = protect_raw(Handle::SELF_PROC, image.as_ptr() as usize, len, rx()).is_ok();
    let wx = (prot::READ | prot::WRITE | prot::EXEC) as u8;
    let wx_denied =
        protect_raw(Handle::SELF_PROC, image.as_ptr() as usize, len, wx) == Err(Errno::EINVAL);
    println!(
        "s882-protect: authorized rx={} wx-deny={}",
        u8::from(rx_ok),
        u8::from(wx_denied)
    );
    Ok(rx_ok && wx_denied)
}

/// R03: a partial range across two ceilings is denied as a whole; the writable VMA narrows.
fn mixed() -> Result<bool, Errno> {
    let writable = memobj_create(2 * PAGE)?;
    let restricted = memobj_create(PAGE)?;
    map_raw(
        Handle::SELF_PROC,
        writable,
        0,
        MIXED_A_ADDR,
        2 * PAGE,
        map::pack(rw() as usize, map::FIXED),
    )?;
    map_raw(
        Handle::SELF_PROC,
        restricted,
        0,
        MIXED_B_ADDR,
        PAGE,
        map::pack(readonly() as usize, map::FIXED),
    )?;
    write32(MIXED_A_ADDR, 0xa1a1_a1a1);
    write32(MIXED_A_ADDR + PAGE, 0xa2a2_a2a2);

    // A page of the writable VMA plus the restricted VMA: the whole change is denied.
    let denied = protect_raw(Handle::SELF_PROC, MIXED_A_ADDR + PAGE, 2 * PAGE, rx())
        == Err(Errno::EACCES);
    // The writable page is untouched and still writable; the restricted page still reads zero.
    write32(MIXED_A_ADDR + PAGE, 0xb2b2_b2b2);
    let unchanged = read32(MIXED_A_ADDR + PAGE) == 0xb2b2_b2b2
        && read32(MIXED_B_ADDR) == 0
        && protect_raw(Handle::SELF_PROC, MIXED_B_ADDR, PAGE, readonly()).is_ok();
    // The writable VMA alone narrows to RX; the read-only VMA still cannot.
    let narrowed = protect_raw(Handle::SELF_PROC, MIXED_A_ADDR, 2 * PAGE, rx()).is_ok();
    let still_denied = protect_raw(Handle::SELF_PROC, MIXED_B_ADDR, PAGE, rx())
        == Err(Errno::EACCES);
    close(writable)?;
    close(restricted)?;
    println!(
        "s882-protect: mixed denied={} unchanged={} narrowed={} still-denied={}",
        u8::from(denied),
        u8::from(unchanged),
        u8::from(narrowed),
        u8::from(still_denied)
    );
    Ok(denied && unchanged && narrowed && still_denied)
}

/// R03: fork copies the ceiling and keeps the authorized transition.
fn fork() -> Result<bool, Errno> {
    let control = memobj_create(PAGE)?;
    let restricted = memobj_create(PAGE)?;
    let writable = memobj_create(PAGE)?;
    map_raw(
        Handle::SELF_PROC,
        control,
        0,
        CONTROL_ADDR,
        PAGE,
        map::pack(rw() as usize, map::FIXED | map::SHARED),
    )?;
    write32(CONTROL_ADDR, 0);
    write32(CONTROL_ADDR + CHILD_STATUS, 0);
    map_raw(
        Handle::SELF_PROC,
        restricted,
        0,
        FORK_RESTRICTED_ADDR,
        PAGE,
        map::pack(readonly() as usize, map::FIXED),
    )?;
    map_raw(
        Handle::SELF_PROC,
        writable,
        0,
        FORK_WRITABLE_ADDR,
        PAGE,
        map::pack(rw() as usize, map::FIXED),
    )?;

    let child = proc_fork(Handle::SELF_PROC, 0)?;
    let thread = thread_create(
        child,
        s882_child_entry as *const () as usize,
        stack_top(),
        0,
    )?;
    let mut code = 0i32;
    proc_wait(child, &mut code)?;
    close(thread)?;
    close(child)?;
    let status = read32(CONTROL_ADDR + CHILD_STATUS);
    close(control)?;
    close(restricted)?;
    close(writable)?;
    let expected = CHILD_DENIED_EXEC | CHILD_ALLOWED_RX | CHILD_DENIED_AGAIN;
    println!(
        "s882-protect: fork code={} status={} expected={}",
        code, status, expected
    );
    Ok(code == 0 && status == expected)
}

fn run() -> Result<(), Errno> {
    if !restricted()? {
        println!("s882-protect: fail restricted");
        return Err(Errno::EACCES);
    }
    if !authorized()? {
        println!("s882-protect: fail authorized");
        return Err(Errno::EACCES);
    }
    if !mixed()? {
        println!("s882-protect: fail mixed");
        return Err(Errno::EACCES);
    }
    if !fork()? {
        println!("s882-protect: fail fork");
        return Err(Errno::EACCES);
    }
    println!("s882-protect: ok");
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => 0,
        Err(error) => {
            println!("s882-protect: error {error:?}");
            1
        }
    }
}
