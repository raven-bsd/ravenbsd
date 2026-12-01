// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K661/K662 `dtrace-diag` probe.
//!
//! The controlled workload for the bootable dtrace diagnostic image. It reports the
//! calling thread id so the operator can build the `dtrace -r ... -t <tid>`
//! selector, then issues a bounded, identical syscall sequence. Every iteration
//! calls `THREAD_SELF`, which is an ordinary traced native syscall (not a
//! `DTRACE_*` control call), so the per-CPU ring holds `BURST` entry records for
//! this thread. The workload ends with a syscall number outside the native table,
//! which the dispatcher rejects with `ENOSYS`; the corresponding `syscall:::return`
//! record carries the raw return value and errno the image gate checks.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::syscall::THREAD_SELF;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{syscall0, syscall6};

entry!(main);

/// Traced syscalls issued after the thread id is printed.
const BURST: usize = 24;

/// A syscall number outside the native table: the dispatcher returns `ENOSYS`.
const UNKNOWN_SYSCALL: usize = 0x7fff;

fn self_tid() -> usize {
    // SAFETY: THREAD_SELF takes no arguments and returns the calling thread id.
    let raw = unsafe { syscall0(THREAD_SELF) };
    usize::try_from(raw).unwrap_or(0)
}

fn main(_args: raven_rt::Args) -> i32 {
    let tid = self_tid();
    if tid == 0 {
        println!("dtrace-diag-probe: fail thread-self");
        return 1;
    }
    println!("dtrace-diag-probe: tid={tid}");

    let mut issued = 0;
    while issued < BURST {
        if self_tid() != tid {
            println!("dtrace-diag-probe: fail thread-self changed");
            return 1;
        }
        issued += 1;
    }

    // SAFETY: the number is outside the native table, so the dispatcher returns
    // `ENOSYS` without reading any argument.
    let raw = unsafe { syscall6(UNKNOWN_SYSCALL, 0, 0, 0, 0, 0, 0) };
    if Errno::from_ret(raw) != Err(Errno::ENOSYS) {
        println!("dtrace-diag-probe: errno-call unexpected");
        return 1;
    }

    println!("dtrace-diag-probe: done");
    0
}
