// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S915 anonymous-map batching fixture.
//!
//! One guest run reports the kernel's per-transaction counters for a 1 MiB anonymous `MAP`, proves
//! that first touch allocates no frame, keeps the forked copy-on-write view intact, keeps a
//! `PROT_NONE` guard page inaccessible to user copies, and finally drives an oversized mapping
//! into the allocator's failure path so the kernel's rollback row proves that no leaf and no frame
//! survives a failed batch.
//!
//! `SYSINFO` is the frame census (`mem_free_pages`); the qtest pins the boot to one vCPU so the
//! delta around a userspace-only first touch is deterministic.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Mapped buffers and raw syscalls; every block documents its contract.

use core::ptr;

use raven_abi::errno::Errno;
use raven_abi::syscall::{SYSINFO, Syscall};
use raven_abi::sysinfo::SysInfo;
use raven_abi::types::Handle;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

/// Page size.
const PAGE: usize = 4096;
/// One mebibyte; the R01 measured range.
const MIB: usize = 1024 * 1024;
/// The oversized range that exhausts the guest's 512 MiB frame pool.
const OVERSIZED: usize = 1024 * MIB;
/// `PROC_FORK` (S50b) is a raw constant in the kernel, not a `raven_abi::syscall` variant.
const PROC_FORK: usize = 0x39;
/// `PROTECT` argument layout is `(process, address, length, protection)`.
const PROTECT: usize = 0x42;
/// Byte written by the parent before the fork.
const PARENT_PATTERN: u8 = 0x5a;
/// Byte written by the child into its copy-on-write page.
const CHILD_PATTERN: u8 = 0xa5;

fn fail(step: &str) -> ! {
    println!("s915: failed {step}");
    sys::exit(1)
}

/// Read the kernel frame census.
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

fn map(len: usize) -> usize {
    match sys::map_anonymous(len) {
        Ok(base) => base,
        Err(_) => fail("map"),
    }
}

fn unmap(base: usize, len: usize) {
    if sys::unmap(Handle::SELF_PROC, base, len).is_err() {
        fail("unmap");
    }
}

/// Fill `len` bytes at `base` with `value`.
///
/// # Safety
///
/// `base..base + len` must be a writable mapping of this process.
unsafe fn fill(base: usize, len: usize, value: u8) {
    // SAFETY: the caller guarantees a writable mapping of `len` bytes.
    unsafe {
        ptr::write_bytes(base as *mut u8, value, len);
    }
}

/// True when every byte in `base..base + len` equals `value`.
///
/// # Safety
///
/// `base..base + len` must be a readable mapping of this process.
unsafe fn all_equal(base: usize, len: usize, value: u8) -> bool {
    let mut offset = 0usize;
    while offset < len {
        // SAFETY: the caller guarantees a readable mapping of `len` bytes.
        if unsafe { *(base as *const u8).add(offset) } != value {
            return false;
        }
        offset = offset.saturating_add(1);
    }
    true
}

/// Child-thread entry: the inherited page still carries the parent pattern, and the child's own
/// write must stay private.
extern "C" fn child_entry(arg: usize) -> ! {
    // SAFETY: the parent mapped `arg..arg + MIB` read/write before the fork and the child inherited
    // the same layout; this thread only touches that range.
    unsafe {
        if !all_equal(arg, MIB, PARENT_PATTERN) {
            sys::thread_exit(1);
        }
        fill(arg, PAGE, CHILD_PATTERN);
    }
    sys::thread_exit(0)
}

/// R01/R03: map 1 MiB and prove the kernel batches the frames and leaves.
fn map_row() -> usize {
    let before = sysinfo();
    let base = map(MIB);
    let after = sysinfo();
    let allocated = before.mem_free_pages.saturating_sub(after.mem_free_pages);
    if allocated < (MIB / PAGE) as u64 {
        fail("map residency");
    }
    println!(
        "s915: map ok len={MIB} resident-pages={allocated} free-pages={}",
        after.mem_free_pages
    );
    base
}

/// R03: first touch of an eagerly mapped anonymous range allocates no frame.
fn touch_row(base: usize) {
    let before = sysinfo();
    // SAFETY: `base` is the live 1 MiB mapping returned by `map_row`.
    unsafe { fill(base, MIB, PARENT_PATTERN) };
    let after = sysinfo();
    let allocated = before.mem_free_pages.saturating_sub(after.mem_free_pages);
    if allocated != 0 {
        fail("first-touch allocation");
    }
    // SAFETY: `base` is still the live 1 MiB mapping.
    if !unsafe { all_equal(base, MIB, PARENT_PATTERN) } {
        fail("first-touch data");
    }
    println!(
        "s915: touch ok pages={} allocated=0 free-pages={}",
        MIB / PAGE,
        after.mem_free_pages
    );
}

/// R03: the fork keeps the parent's mapping private and copy-on-write.
fn fork_row(base: usize) {
    let child_stack = map(2 * PAGE);
    let stack_top = child_stack.saturating_add(2 * PAGE);
    // SAFETY: PROC_FORK takes the scalar self-process handle and a zero flag word; every non-zero
    // flag bit is EINVAL in v1.
    let raw = unsafe { sys::syscall2(PROC_FORK, Handle::SELF_PROC.0 as usize, 0) };
    let child = match Errno::from_ret(raw) {
        Ok(value) => Handle(value as u32),
        Err(_) => fail("fork"),
    };
    if sys::thread_create(child, child_entry as *const () as usize, stack_top, base).is_err() {
        fail("fork thread");
    }
    let mut code = -1i32;
    // SAFETY: PROC_WAIT takes the child process handle and a live writable i32 status word.
    let waited = unsafe {
        sys::syscall2(
            Syscall::PROC_WAIT as usize,
            child.0 as usize,
            &mut code as *mut i32 as usize,
        )
    };
    if Errno::from_ret(waited).is_err() || code != 0 {
        fail("fork wait");
    }
    // SAFETY: the parent range is still the live 1 MiB mapping.
    if !unsafe { all_equal(base, MIB, PARENT_PATTERN) } {
        fail("fork parent copy");
    }
    let _ = sys::handle_close(child);
    unmap(child_stack, 2 * PAGE);
    println!("s915: fork ok child={} parent-bytes={MIB}", code);
}

/// R02/R03: a `PROT_NONE` guard page still rejects a kernel user copy with EFAULT.
fn guard_row() {
    let base = map(2 * PAGE);
    // SAFETY: PROTECT takes scalar arguments; `base + PAGE` is the live second page of the
    // mapping and zero selects no access.
    let protected = unsafe {
        sys::syscall4(
            PROTECT,
            Handle::SELF_PROC.0 as usize,
            base.saturating_add(PAGE),
            PAGE,
            0,
        )
    };
    if protected < 0 {
        fail("guard protect");
    }
    // SAFETY: DEBUG_WRITE reads the caller range through usercopy; the guard page is mapped but
    // supervisor-only, so the probe must fail without faulting the kernel.
    let probe = unsafe { sys::syscall2(Syscall::DEBUG_WRITE as usize, base + PAGE, 4) };
    if probe != -(Errno::EFAULT.0 as isize) {
        fail("guard usercopy");
    }
    unmap(base, 2 * PAGE);
    println!("s915: guard ok");
}

/// R02: an oversized mapping exhausts the frame pool mid-batch; the kernel's rollback row carries
/// `leaked=0 present=0`.
fn oom_row() {
    match sys::map_anonymous(OVERSIZED) {
        Ok(base) => {
            unmap(base, OVERSIZED);
            fail("oversized map succeeded");
        }
        Err(Errno::ENOMEM) => {}
        Err(_) => fail("oversized map error"),
    }
    println!("s915: oom ok len={OVERSIZED} result=ENOMEM");
}

fn main(_args: raven_rt::Args) -> i32 {
    let base = map_row();
    touch_row(base);
    fork_row(base);
    unmap(base, MIB);
    guard_row();
    oom_row();
    0
}
