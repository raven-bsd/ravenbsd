// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! BCM2712 PCIe root-complex and RP1 kernel seam.
//!
//! **UNVERIFIED.** This module has never run on a Pi 5. It is the kernel side of the
//! `raven-pci` model: map the controller register block, drive the BCMstb indirect config cycle
//! and discover the RP1 endpoint behind the root port. It deliberately does not touch the RP1
//! mailbox or load firmware; `raven-rp1` describes that protocol and a later ticket wires it once
//! a board log exists.
//!
//! The BCM2711 (Pi 4) root complex uses the same BCMstb indirect config protocol, so the seam
//! also carries the BCM2711 config-target filter, the link-status predicates and the outbound
//! window encoding that the Pi 4 board path needs. Those are pure register semantics with host
//! tests in `pcie_ut.rs`; the PERST release and the link-training poll still need a board log.
//!
//! The Pi 5 firmware device tree supplies the controller window (`0x10_0012_0000 + 0x9310` in the
//! B54 fixture) and the RP1 window. It supplies no ECAM range, so config space goes through the
//! indirect index/data registers. Both facts are device-tree OBSERVED and hardware UNVERIFIED.
//!
//! The module is declared by `kernel/src/arch/mod.rs` (a shared-additive wiring file) with
//! `#[path = "aarch64/pcie.rs"]`, because the architecture module tree itself is outside this
//! ticket's Owns paths.

// The Pi 5 platform path that calls the seam lands in a later ticket; until then the module is
// compiled but unused, and the seam is the deliverable.
#![allow(dead_code)]

use raven_pci::config::NO_DEVICE;
use raven_pci::{Bdf, ConfigSpace, DiscoverError, Indirect, Rp1Device, Rp1Window, Scan, discover};
use raven_rmm::MapError;

use crate::memory::mmio::map_mmio;

/// Bus the RP1 endpoint is expected to enumerate on. UNVERIFIED; a board log must confirm it.
pub const RP1_BUS: u8 = 1;

/// Highest 32-bit config-register offset in one function's config space (NetBSD
/// `bcmstb_conf_read` rejects anything above it).
pub const CONFIG_OFFSET_MAX: u16 = 0xFFC;

/// `PCIE_MISC_PCIE_STATUS` register (NetBSD `bcm2838_pcie.h`).
pub const MISC_PCIE_STATUS: u32 = 0x4068;
/// PHY link is up.
pub const STATUS_PHYLINKUP: u32 = 1 << 4;
/// Data link is active.
pub const STATUS_DL_ACTIVE: u32 = 1 << 5;
/// The controller is in root-complex mode.
pub const STATUS_ROOT_COMPLEX: u32 = 1 << 7;
/// Link-training poll bound: NetBSD `bcmstb_setup` waits 100 times at 1 ms.
pub const LINK_POLL_LIMIT: u32 = 100;

/// `REG_BUS_WINDOW_LOW`: outbound window, PCI-address low word (FreeBSD `bcm2838_pci.c`).
pub const BUS_WINDOW_LOW: u32 = 0x400C;
/// `REG_BUS_WINDOW_HIGH`: outbound window, PCI-address high word.
pub const BUS_WINDOW_HIGH: u32 = 0x4010;
/// `REG_CPU_WINDOW_LOW`: outbound window base/limit in 1 MiB units.
pub const CPU_WINDOW_LOW: u32 = 0x4070;
/// `REG_CPU_WINDOW_START_HIGH`: outbound window start, bits 32..39.
pub const CPU_WINDOW_START_HIGH: u32 = 0x4080;
/// `REG_CPU_WINDOW_END_HIGH`: outbound window end, bits 32..39.
pub const CPU_WINDOW_END_HIGH: u32 = 0x4084;

/// Why the seam cannot map or enumerate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcieError {
    /// The register window is empty or larger than the address space.
    Empty,
    /// The controller window does not fit the kernel address space.
    TooLarge,
    /// The kernel MMIO map refused the register window.
    Map(MapError),
    /// No unique RP1 endpoint answered.
    Discover(DiscoverError),
}

impl core::fmt::Display for PcieError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty PCIe register window"),
            Self::TooLarge => f.write_str("PCIe register window is too large"),
            Self::Map(error) => write!(f, "PCIe register map failed: {error}"),
            Self::Discover(error) => write!(f, "RP1 discovery failed: {error}"),
        }
    }
}

/// A mapped 32-bit controller register window.
///
/// The pointer stays private: every access is bounds checked against `length`, so a wrong offset
/// cannot read outside the mapped block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MmioWindow {
    base: *mut u8,
    length: usize,
}

impl MmioWindow {
    /// Wrap an existing device mapping.
    ///
    /// # Safety
    ///
    /// `base` must point to a device-nGnRE (or equally side-effect-safe) mapping of at least
    /// `length` bytes that stays valid for the lifetime of this value, and `base` must be
    /// 4-byte aligned.
    #[must_use]
    pub unsafe fn new(base: *mut u8, length: usize) -> Option<Self> {
        if base.is_null() || length < 4 || base.align_offset(4) != 0 {
            return None;
        }
        Some(Self { base, length })
    }

    /// Mapped length in bytes.
    #[must_use]
    pub const fn length(self) -> usize {
        self.length
    }

    fn locate(self, offset: u32) -> Option<usize> {
        if offset & 3 != 0 {
            return None;
        }
        let start = offset as usize;
        let end = start.checked_add(4)?;
        if end > self.length {
            return None;
        }
        Some(start)
    }
}

impl raven_pci::RegisterWindow for MmioWindow {
    fn read32(&mut self, offset: u32) -> u32 {
        match self.locate(offset) {
            // SAFETY: `locate` proved a 4-byte aligned slot inside the mapping `new` accepted;
            // that mapping is device memory, so a volatile read is the only legal access.
            Some(start) => unsafe { core::ptr::read_volatile(self.base.add(start).cast::<u32>()) },
            // An out-of-range register access is a kernel bug; all ones keeps a caller from
            // interpreting a zero read as a valid response.
            None => u32::MAX,
        }
    }

    fn write32(&mut self, offset: u32, value: u32) {
        if let Some(start) = self.locate(offset) {
            // SAFETY: `locate` proved a 4-byte aligned slot inside the mapping and the block is
            // device memory; the volatile write is the intended side effect.
            unsafe {
                core::ptr::write_volatile(self.base.add(start).cast::<u32>(), value);
            }
        }
    }
}

/// Map the controller register block through the kernel's device-MMIO window.
///
/// # Errors
///
/// Returns [`PcieError::Empty`] for a zero-length block, [`PcieError::TooLarge`] when the block
/// does not fit a kernel address, or [`PcieError::Map`] when the kernel refuses the mapping.
pub fn map_controller(base: u64, length: u64) -> Result<MmioWindow, PcieError> {
    if length < 4 {
        return Err(PcieError::Empty);
    }
    let length = usize::try_from(length).map_err(|_| PcieError::TooLarge)?;
    let pointer = map_mmio(base, length).map_err(PcieError::Map)?;
    // SAFETY: `map_mmio` returned a device mapping of exactly `length` bytes at `pointer`; it is
    // page-aligned and therefore 4-byte aligned, and the mapping lives for the kernel's lifetime.
    unsafe { MmioWindow::new(pointer, length) }.ok_or(PcieError::Empty)
}

/// A BCM2711 config-space view over the BCMstb indirect registers.
///
/// The donor filters two classes of access before any controller cycle: offsets past the last
/// 32-bit config word (NetBSD `bcmstb_conf_read` / `bcmstb_conf_write`) and any bus-0 target
/// other than the root port (FreeBSD `bcm_pcib_is_valid_quad`, because probing those targets
/// locks the BCM2711 memory controller). A filtered access reads as [`NO_DEVICE`] and writes are
/// dropped, exactly like a missing function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndirectConfig {
    indirect: Indirect<MmioWindow>,
}

impl IndirectConfig {
    /// Wrap a mapped controller register window.
    #[must_use]
    pub const fn new(window: MmioWindow) -> Self {
        Self {
            indirect: Indirect::new(window),
        }
    }

    /// Return the register window.
    #[must_use]
    pub fn release(self) -> MmioWindow {
        self.indirect.release()
    }
}

impl ConfigSpace for IndirectConfig {
    fn read32(&mut self, bdf: Bdf, offset: u16) -> u32 {
        if !config_target(bdf, offset) {
            return NO_DEVICE;
        }
        self.indirect.read32(bdf, offset)
    }

    fn write32(&mut self, bdf: Bdf, offset: u16, value: u32) {
        if config_target(bdf, offset) {
            self.indirect.write32(bdf, offset, value);
        }
    }
}

/// Donor config-target filter.
///
/// `offset` is the one-function limit from `bcmstb_conf_read`; the bus-0 rule is
/// `bcm_pcib_is_valid_quad`, which allows only the root port (0:0.0) there.
fn config_target(bdf: Bdf, offset: u16) -> bool {
    offset <= CONFIG_OFFSET_MAX && (bdf.bus() != 0 || (bdf.device() == 0 && bdf.function() == 0))
}

/// Whether the controller reports a trained link.
///
/// Donor `bcmstb_setup` waits for `PCIE_PHYLINKUP` and `PCIE_DL_ACTIVE` together.
#[must_use]
pub fn link_ready(status: u32) -> bool {
    let required = STATUS_PHYLINKUP | STATUS_DL_ACTIVE;
    status & required == required
}

/// Whether the controller is in root-complex mode (`PCIE_PORT`).
#[must_use]
pub fn root_complex(status: u32) -> bool {
    status & STATUS_ROOT_COMPLEX != 0
}

/// Inbound-window size code for an address width in bits.
///
/// Donor `bcmstb_encode_size`: 4 KiB..32 KiB maps to 28..=31, 64 KiB..32 GiB maps to 1..=20, and
/// everything else is invalid.
#[must_use]
#[allow(clippy::arithmetic_side_effects)] // The match narrows `bits`, so neither operation can overflow.
pub fn inbound_size(bits: u32) -> Option<u32> {
    match bits {
        12..=15 => Some(28 + (bits - 12)),
        16..=35 => Some(1 + (bits - 16)),
        _ => None,
    }
}

/// One CPU-to-PCI outbound memory window in controller register form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryWindow {
    /// PCI-address low word (`BUS_WINDOW_LOW`).
    pub bus_low: u32,
    /// PCI-address high word (`BUS_WINDOW_HIGH`).
    pub bus_high: u32,
    /// Base and limit in 1 MiB units (`CPU_WINDOW_LOW`).
    pub cpu_low: u32,
    /// Window start, bits 32..39 (`CPU_WINDOW_START_HIGH`).
    pub cpu_start_high: u32,
    /// Window end, bits 32..39 (`CPU_WINDOW_END_HIGH`).
    pub cpu_end_high: u32,
}

/// Encode one outbound window exactly as the donor programs its five registers.
///
/// Donor: FreeBSD `bcm2838_pci.c` `encode_cpu_window_low`, `encode_cpu_window_start_high` and
/// `encode_cpu_window_end_high`, called from `bcm_pcib_attach`. Returns `None` for an empty
/// window or an end address that overflows, which the donor cannot represent.
#[must_use]
pub fn memory_window(pci_base: u64, cpu_base: u64, size: u64) -> Option<MemoryWindow> {
    if size == 0 {
        return None;
    }
    let end = cpu_base.checked_add(size)?.checked_sub(1)?;
    Some(MemoryWindow {
        bus_low: pci_base as u32,
        bus_high: (pci_base >> 32) as u32,
        cpu_low: ((cpu_base >> 16) & 0xFFF0 | (end & 0xFFF0_0000)) as u32,
        cpu_start_high: ((cpu_base >> 32) & 0xFF) as u32,
        cpu_end_high: ((end >> 32) & 0xFF) as u32,
    })
}

/// Map the controller and build its config-space backend.
///
/// # Errors
///
/// Returns the [`map_controller`] error.
pub fn config(base: u64, length: u64) -> Result<IndirectConfig, PcieError> {
    Ok(IndirectConfig::new(map_controller(base, length)?))
}

/// Map the controller and find the RP1 endpoint.
///
/// `registers` is the controller register window from the device tree; `window` is the RP1
/// child window. The endpoint is expected on [`RP1_BUS`]; a board log must confirm the bus
/// number before this result is trusted.
///
/// # Errors
///
/// Returns [`PcieError::Map`] when the register block cannot be mapped and
/// [`PcieError::Discover`] when no unique endpoint covers the window.
pub fn enumerate_rp1(
    registers_base: u64,
    registers_length: u64,
    window: Rp1Window,
) -> Result<Rp1Device, PcieError> {
    let mut config = config(registers_base, registers_length)?;
    discover(&mut config, Scan::single(RP1_BUS), window).map_err(PcieError::Discover)
}

#[cfg(test)]
#[path = "pcie_ut.rs"]
mod tests;
