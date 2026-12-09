// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S920 cheap native syscall fixture.
//!
//! A loop of `CLOCK_GET` calls measures the cheap native path with the cycle counter. The FP/SIMD
//! guard keeps a value in a vector register across a plain syscall and across `NANOSLEEP` (which
//! blocks and lets another thread run), so a kernel that drops the user FP/SIMD state is caught.
//! With `s920-trace=1` the kernel prints the fast-path resolution counters at the final thread
//! exit; the case asserts `slow_lookups=0` and `bound=pass`.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls and register probes; every block documents its contract.

use core::arch::asm;

use raven_abi::types::Timespec;
use raven_abi::types::clock;
use raven_abi::syscall::Syscall;
use raven_rt::entry;
use raven_rt::println;

entry!(main);

/// Cheap native calls in the timing loop.
const CALLS: usize = 4096;
/// Sleep that forces a scheduling point for the FP/SIMD preemption row.
const SLEEP_NS: usize = 10_000_000;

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
    // SAFETY: the caller passes valid registers for the RavenBSD ABI; the kernel validates every
    // pointer. The instruction clobbers rcx and r11 on x86-64, x0 is the result on aarch64.
    #[cfg(target_arch = "x86_64")]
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
    #[cfg(target_arch = "aarch64")]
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

fn clock_get() -> Result<Timespec, &'static str> {
    let mut timespec = Timespec::default();
    let raw = unsafe {
        syscall6(
            Syscall::CLOCK_GET as usize,
            clock::MONOTONIC as usize,
            &mut timespec as *mut Timespec as usize,
            0,
            0,
            0,
            0,
        )
    };
    if raw < 0 {
        return Err("clock_get failed");
    }
    Ok(timespec)
}

/// Unit of [`mark`], printed with the per-call measurement.
#[cfg(target_arch = "x86_64")]
const MARK_UNIT: &str = "cycles_per_call";
/// Unit of [`mark`], printed with the per-call measurement.
#[cfg(target_arch = "aarch64")]
const MARK_UNIT: &str = "ns_per_call";

/// A monotonic counter for the per-call measurement.
#[inline(always)]
fn mark() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        let low: u32;
        let high: u32;
        // SAFETY: rdtsc is readable at ring 3 when CR4.TSD is clear, which the kernel leaves clear.
        unsafe {
            asm!("rdtsc", out("eax") low, out("edx") high, options(nostack, preserves_flags));
        }
        (u64::from(high) << 32) | u64::from(low)
    }
    #[cfg(target_arch = "aarch64")]
    {
        // CNTVCT_EL0 is trapped for EL0 on this kernel, so the monotonic clock syscall is the
        // user-readable timer.
        let timespec = clock_get().unwrap_or_default();
        u64::try_from(timespec.tv_sec)
            .unwrap_or(0)
            .saturating_mul(1_000_000_000)
            .saturating_add(u64::try_from(timespec.tv_nsec).unwrap_or(0))
    }
}

/// Keep a value in a vector register across one syscall and return whether it survived.
#[cfg(target_arch = "x86_64")]
fn fp_survives(number: usize, arg0: usize) -> bool {
    const PATTERN: u64 = 0x1122_3344_5566_7788;
    let after: u64;
    let result: isize;
    // SAFETY: the asm block issues one register-preserving probe around a documented syscall; the
    // user pattern stays in xmm0, which the kernel must save and restore. rcx/r11 are the syscall
    // clobbers.
    unsafe {
        asm!(
            "movq xmm0, {pattern}",
            "syscall",
            "movq {after}, xmm0",
            pattern = in(reg) PATTERN,
            after = out(reg) after,
            inlateout("rax") number => result,
            in("rdi") arg0,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    after == PATTERN && result >= 0
}

/// Keep a value in a vector register across one syscall and return whether it survived.
///
/// The kernel target is soft-float, so the asm block selects the FP extension locally; the kernel
/// still has to save and restore the user vector state across the syscall.
#[cfg(target_arch = "aarch64")]
fn fp_survives(number: usize, arg0: usize) -> bool {
    const PATTERN: u64 = 0x1122_3344_5566_7788;
    let after: u64;
    let result: isize;
    // SAFETY: the asm block issues one register-preserving probe around a documented syscall; the
    // user pattern stays in d0, which the kernel must save and restore.
    unsafe {
        asm!(
            ".arch armv8-a+fp",
            "fmov d0, {pattern}",
            "svc #0",
            "fmov {after}, d0",
            pattern = in(reg) PATTERN,
            after = out(reg) after,
            in("x8") number,
            inlateout("x0") arg0 => result,
            options(nostack),
        );
    }
    after == PATTERN && result >= 0
}

/// Safe wrapper for the architecture-specific FP/SIMD probe.
#[cfg(target_arch = "x86_64")]
fn fp_probe(number: usize, arg0: usize) -> bool {
    fp_survives(number, arg0)
}

/// Safe wrapper for the architecture-specific FP/SIMD probe.
#[cfg(target_arch = "aarch64")]
fn fp_probe(number: usize, arg0: usize) -> bool {
    fp_survives(number, arg0)
}

fn run() -> Result<(), &'static str> {
    let sleep_syscall = Syscall::NANOSLEEP as usize;

    let start = mark();
    let mut previous = (0i64, 0i64);
    for _ in 0..CALLS {
        let timespec = clock_get()?;
        let current = (timespec.tv_sec, timespec.tv_nsec);
        if current < previous {
            return Err("clock_get went backwards");
        }
        previous = current;
    }
    let elapsed = mark().wrapping_sub(start);
    let per_call = elapsed
        .checked_div(CALLS as u64)
        .ok_or("counter division failed")?;
    println!("s920: cheap calls={CALLS} {MARK_UNIT}={per_call}");

    if !fp_probe(Syscall::YIELD as usize, 0) {
        return Err("fp state lost across yield");
    }
    if !fp_probe(sleep_syscall, SLEEP_NS) {
        return Err("fp state lost across nanosleep");
    }
    println!("s920: fp ok");
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("s920: done");
            0
        }
        Err(message) => {
            println!("s920: {message}");
            1
        }
    }
}
