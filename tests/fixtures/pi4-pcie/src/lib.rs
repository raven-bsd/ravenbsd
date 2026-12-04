// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host harness for the kernel BCM2711 PCIe seam.
//!
//! `kernel/src/arch/aarch64/pcie.rs` is compiled for aarch64 only, so the host gate cannot build
//! it through the kernel crate. This fixture includes the same product file and supplies the one
//! kernel-only dependency (`map_mmio`) as a stub; the seam's pure config-window, link and window
//! encoding logic and its unit tests then run on the host.

#![cfg_attr(not(test), no_std)]

/// Host stand-in for the kernel device-MMIO mapper.
///
/// The seam tests never map device memory; they build an `MmioWindow` over a local register
/// array. The stub keeps `map_controller` type-checked and reports the same refusal a host
/// mapping would get.
pub mod memory {
    /// Device-MMIO mapping seam.
    pub mod mmio {
        use raven_rmm::MapError;

        /// Refuse every mapping: there is no kernel paging context in a host test.
        pub fn map_mmio(_physical: u64, _length: usize) -> Result<*mut u8, MapError> {
            Err(MapError::NotDeviceMemory)
        }
    }
}

#[path = "../../../../kernel/src/arch/aarch64/pcie.rs"]
pub mod pcie;
