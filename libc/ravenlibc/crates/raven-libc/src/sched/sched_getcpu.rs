// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `sched_getcpu(3)`.
use core::ffi::c_int;

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use raven_libc_proc::syscall_backend::PROC_SELF_INFO;

/// `PROC_SELF_INFO` answer length that appends the executing CPU after the 61-word K391 block.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
const SELF_INFO_CPU_WORDS: usize = 62;
/// Index of the CPU word in that answer (byte 488).
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
const SELF_INFO_CPU_WORD: usize = 61;

/// The CPU executing this call.
///
/// FreeBSD `sys/kern/kern_synch.c` `sys_sched_getcpu` returns `td->td_oncpu`. Raven answers the
/// same question from the calling thread's CPU word in the `PROC_SELF_INFO` diagnostic block.
#[unsafe(no_mangle)]
pub extern "C" fn sched_getcpu() -> c_int {
    #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
    {
        let mut words = [0u64; SELF_INFO_CPU_WORDS];
        // SAFETY: `words` is a live array; the kernel validates the pointer and count and writes
        // exactly `words.len()` words.
        let raw = unsafe {
            raven_libc_sys::arch::syscall2(PROC_SELF_INFO, words.as_mut_ptr() as usize, words.len())
        };
        if raven_libc_sys::errno::ret(raw).is_err() {
            return -1;
        }
        return words
            .get(SELF_INFO_CPU_WORD)
            .and_then(|cpu| c_int::try_from(*cpu).ok())
            .unwrap_or(-1);
    }
    #[cfg(not(any(target_os = "none", target_os = "ravenbsd")))]
    {
        // The host backend has no kernel CPU identity; the single-CPU contract is zero.
        0
    }
}
