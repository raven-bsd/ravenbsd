// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! aarch64 self-tests selected by `selftest=` on the kernel command line.

use crate::cmdline::CmdLine;
use crate::kprintln;

/// Run the self-test named by `selftest=`, if any.
pub fn run(cmdline: &CmdLine) {
    match cmdline.get("selftest") {
        Some("brk") => breakpoint(),
        // Behaves as on x86-64: allocate, free and grow, then report the heap statistics.
        Some("heap") => crate::memory::heap::selftest(),
        Some("km01") => crate::memory::km01_selftest::run(),
        Some("km01-a02") => crate::memory::km01_a02_selftest::run(),
        Some("km01-a03") => crate::memory::km01_a03_selftest::run(),
        Some("km01-a05") => crate::memory::km01_a05_selftest::run(),
        Some("timer") => crate::time::selftest(),
        Some("sched") => crate::sched::selftest::run(),
        Some("kernel-worker-exit") => crate::sched::selftest::kernel_exit::run(),
        #[cfg(not(raven_pi4))]
        Some("boot-console-async") => crate::log::boot_output_selftest(),
        #[cfg(not(raven_pi4))]
        Some("uart-tx") => super::serial::tx::selftest(false),
        #[cfg(not(raven_pi4))]
        Some("uart-tx-panic") => super::serial::tx::selftest(true),
        Some("user-return-retirement") => crate::sched::selftest::retirement::run(),
        Some("smp") => crate::sched::smp::selftest::run(),
        Some("cyclic-smp") => crate::time::cyclic_smp_selftest(),
        #[cfg(feature = "boot-modules")]
        Some("module-load" | "module-engine") => crate::module::run_signed_selftest(),
        _ => {}
    }
}

#[inline(never)]
fn breakpoint() {
    // SAFETY: BRK #0x13 raises a synchronous BRK exception (EC 0x3c). The vector handler prints
    // the trap frame and exits the test with failure; this instruction does not return in that
    // path. If a future handler returns, execution continues on the next line.
    unsafe {
        core::arch::asm!("brk #0x13");
    }
    kprintln!("selftest: brk returned");
}
