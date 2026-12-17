// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The last temporary kernel worker must not terminate the shared kernel/idle process.

use core::sync::atomic::Ordering;

use crate::{boot, kprintln, sched};
use sched::thread::ThreadState;

/// Run on the adopted boot/idle context, which is not an accounted worker.
pub fn run() -> ! {
    let process = sched::kernel_process().expect("kernel process");
    let initial_workers = process.threads.load(Ordering::Acquire);
    let worker = sched::spawn_kernel("kernel-exit-probe", || {}).expect("kernel worker");
    while worker.state() != ThreadState::Dead {
        sched::yield_now();
    }
    if process.exiting.load(Ordering::Acquire) || process.torn_down.load(Ordering::Acquire) {
        kprintln!("selftest: kernel worker exit failed: kernel process terminated");
        boot::exit_qemu(0x11);
    }
    if process.threads.load(Ordering::Acquire) != initial_workers {
        kprintln!("selftest: kernel worker exit failed: worker count not restored");
        boot::exit_qemu(0x11);
    }
    // A second worker must still be schedulable after the first was the last counted thread.
    let worker = sched::spawn_kernel("kernel-exit-again", || {}).expect("second kernel worker");
    while worker.state() != ThreadState::Dead {
        sched::yield_now();
    }
    kprintln!("selftest: kernel worker exit ok");
    boot::exit_qemu(0x10)
}
