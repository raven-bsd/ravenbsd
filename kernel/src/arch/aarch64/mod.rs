// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! aarch64 architecture support.

pub mod ap_start;
pub mod boottime;
#[allow(dead_code)] // `feed_byte`/diagnostic accessors are ready for the USB/kbd path.
pub mod console;
// QEMU's boot-consumer self-test uses a no-display sink, without linking Pi pixel storage.
#[cfg_attr(not(raven_pi4), path = "fb_inactive.rs")]
pub mod fb;
pub mod fdt;
pub mod fpu;
pub mod gic;
/// The single kernel scheme-IPC module lives at the crate root on both architectures.
///
/// This re-export keeps the existing aarch64 import paths (`crate::arch::aarch64::ipc::...`)
/// resolving to that one instance; it is not a second module. The consumers outside S39's Owns
/// can switch to `crate::ipc` in a follow-up.
pub(crate) use crate::ipc;
pub mod irq;
pub mod kmain;
pub mod mmu;
pub mod percpu;
#[cfg(raven_pi4)]
pub mod pi4;
pub mod psci;
pub mod selftest;
pub mod serial;
/// The C19 aarch64 signal-frame layout; the vectors call into it when the S44 model merges.
#[allow(dead_code)]
pub mod signal;
pub mod start;
pub mod syscall;
pub mod timer;
pub mod vectors;

/// Halts the current CPU forever.
///
/// Interrupts stay masked: the early-boot kernel never enables them, so `wfi` only wakes on an
/// SError or debug event, after which the loop halts again.
pub fn halt() -> ! {
    loop {
        // SAFETY: WFI is valid at EL1 and touches no memory or stack.
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Power the machine off through PSCI `SYSTEM_OFF`.
///
/// QEMU `virt` implements this. A real Pi 4 firmware that lacks PSCI SYSTEM_OFF falls back to
/// `halt`; the board power path remains a named hardware blocker in `docs/power.md`.
pub fn poweroff() -> ! {
    serial::tx::finish();
    psci::system_off()
}

/// Reset the machine through PSCI `SYSTEM_RESET`.
pub fn reset() -> ! {
    serial::tx::finish();
    psci::system_reset()
}
