// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD Raspberry Pi 4 platform server (`plat:` scheme).
//!
//! `platd` owns the VideoCore mailbox and the GPIO/pinmux arbiter. The Pi kernel owns RNG200
//! and supplies `plat:` entropy requests through its qualified random pool. The QEMU/host
//! path uses the deterministic fake backend; the hardware path accepts mapped MMIO/DMA
//! capabilities from the supervisor.
//!
//! The crate is `#![forbid(unsafe_code)]`: register access goes through `raven-driver`'s bounded
//! `MmioRegion`/`DmaRegion`, and the mailbox codec is pure `raven-plat` code.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod handler;
#[cfg(target_os = "none")]
mod hardware;
#[cfg(all(target_os = "none", feature = "bluetooth-service"))]
mod hci_check;
#[cfg(target_os = "none")]
mod program;

#[cfg(not(target_os = "none"))]
fn main() {}
