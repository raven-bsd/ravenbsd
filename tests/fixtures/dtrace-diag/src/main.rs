// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K661 `dtrace-diag` probe.
//!
//! The controlled workload for the bootable dtrace diagnostic image. It reports the
//! calling thread id so the operator can build the `dtrace -r 8 -t <tid>` selector,
//! then issues a bounded, identical syscall sequence. Every iteration calls
//! `THREAD_SELF`, which is an ordinary traced native syscall (not a `DTRACE_*`
//! control call), so the per-CPU ring holds at least `BURST` entry records for this
//! thread after the probe exits.

#![no_std]
#![no_main]

use raven_abi::syscall::THREAD_SELF;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::syscall0;

entry!(main);

/// Traced syscalls issued after the thread id is printed.
const BURST: usize = 24;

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

    println!("dtrace-diag-probe: done");
    0
}
