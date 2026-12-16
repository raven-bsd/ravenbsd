// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! PCIe inbound (device-to-CPU) DMA window decoding and BCM2711 BAR2 programming.
//!
//! The Pi 4 firmware patches the PCIe `dma-ranges` bus base per memory size. On 4 GiB and
//! larger boards the inbound viewport may start above 4 GiB so it cannot collide with the
//! outbound memory window near 3 GiB. The BCM2711 inbound BAR2 register accepts a power-of-two
//! window aligned to its size; the size field uses the same encoding as Linux's
//! `brcm_pcie_encode_ibar_size`.

/// One PCIe inbound (device-to-CPU) window decoded from a root complex's `dma-ranges`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InboundWindow {
    /// Address as seen by the PCIe device.
    pub pci_base: u64,
    /// Address in the CPU physical address space.
    pub cpu_base: u64,
    /// Window length in bytes.
    pub size: u64,
}

/// Register values for the BCM2711 inbound BAR2 viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InboundProgram {
    /// Address as seen by the PCIe device.
    pub pci_base: u64,
    /// Power-of-two hardware window size.
    pub window_size: u64,
    /// Encoded BAR2 size field (SCB port sizes are encoded separately).
    pub size_code: u32,
    /// Value for `PCIE_MISC_RC_BAR2_CONFIG_LO`.
    pub bar_config_lo: u32,
    /// Value for `PCIE_MISC_RC_BAR2_CONFIG_HI`.
    pub bar_config_hi: u32,
}

impl InboundWindow {
    /// Validate the window and derive the BCM2711 BAR2 register values.
    ///
    /// The STB inbound BAR2 CPU base is hardwired to the start of system memory, so only a
    /// zero `cpu_base` can be programmed. The PCI base must be aligned to the rounded-up
    /// power-of-two window size. Linux also rejects a PCI base strictly between 2 GiB and
    /// 4 GiB, which cannot satisfy the hardware viewport alignment rules.
    #[must_use]
    pub fn program(self) -> Option<InboundProgram> {
        self.program_with_scb_sizes(&[])
    }

    /// Derive the viewport from memory-controller sizes when firmware supplies them.
    /// The allocation limit remains `self.size`, even if the hardware viewport is larger.
    #[must_use]
    pub fn program_with_scb_sizes(self, sizes: &[u64]) -> Option<InboundProgram> {
        if self.cpu_base != 0 || self.size == 0 {
            return None;
        }
        self.pci_base.checked_add(self.size)?;
        let total = if sizes.is_empty() {
            self.size
        } else {
            let mut total = 0u64;
            for &size in sizes {
                if size < 0x1_0000 || !size.is_power_of_two() {
                    return None;
                }
                encode_ibar_size(size)?;
                total = total.checked_add(size)?;
            }
            if total < self.size {
                return None;
            }
            total
        };
        let window_size = total.checked_next_power_of_two()?;
        self.pci_base.checked_add(window_size)?;
        if self.pci_base & (window_size - 1) != 0 {
            return None;
        }
        if self.pci_base > 0x8000_0000 && self.pci_base < 0x1_0000_0000 {
            return None;
        }
        let size_code = encode_ibar_size(window_size)?;
        let bar_config_lo = (self.pci_base as u32 & !0x1f) | size_code;
        let bar_config_hi = (self.pci_base >> 32) as u32;
        Some(InboundProgram {
            pci_base: self.pci_base,
            window_size,
            size_code,
            bar_config_lo,
            bar_config_hi,
        })
    }
}

/// Encode a power-of-two inbound window size for `RC_BAR2_CONFIG_LO`.
///
/// Mirrors Linux `brcm_pcie_encode_ibar_size`: 4 KiB..32 KiB use the low range, 64 KiB..32 GiB
/// use `log2(size) - 15`.
#[must_use]
pub fn encode_ibar_size(size: u64) -> Option<u32> {
    if size == 0 || !size.is_power_of_two() {
        return None;
    }
    let log2 = size.trailing_zeros();
    if (12..=15).contains(&log2) {
        Some((log2 - 12) + 0x1c)
    } else if (16..=35).contains(&log2) {
        Some(log2 - 15)
    } else {
        None
    }
}

/// Decode the first non-empty memory entry from a `dma-ranges` cell list.
///
/// Cells are the big-endian 32-bit values yielded by `Fdt`/`Node::cells`. A three-cell child
/// address starts with the PCI `phys.hi` flags word; only memory space (type 2 or 3) is
/// accepted. The returned CPU base and size are combined from `parent_cells`/`size_cells`.
#[must_use]
pub fn decode_dma_ranges(
    cells: &[u64],
    child_cells: u32,
    parent_cells: u32,
    size_cells: u32,
) -> Option<InboundWindow> {
    if child_cells == 0
        || child_cells > 3
        || parent_cells == 0
        || parent_cells > 2
        || size_cells == 0
        || size_cells > 2
    {
        return None;
    }
    let mut index = 0usize;
    loop {
        let flags = if child_cells == 3 {
            Some(*cells.get(index)?)
        } else {
            None
        };
        if child_cells == 3 {
            index = index.checked_add(1)?;
        }
        let address_cells = if child_cells == 3 { 2 } else { child_cells };
        let pci_base = read_cells(cells, &mut index, address_cells)?;
        let cpu_base = read_cells(cells, &mut index, parent_cells)?;
        let size = read_cells(cells, &mut index, size_cells)?;
        if size == 0 {
            continue;
        }
        if let Some(flags) = flags {
            let space = (flags >> 24) & 0x3;
            if space != 2 && space != 3 {
                continue;
            }
        }
        return Some(InboundWindow {
            pci_base,
            cpu_base,
            size,
        });
    }
}

fn read_cells(cells: &[u64], index: &mut usize, count: u32) -> Option<u64> {
    let mut value = 0u64;
    let mut remaining = count;
    while remaining > 0 {
        let cell = *cells.get(*index)? & 0xffff_ffff;
        *index = index.checked_add(1)?;
        value = value.checked_shl(32)?.checked_add(cell)?;
        remaining -= 1;
    }
    Some(value)
}

#[cfg(test)]
#[path = "inbound_ut.rs"]
mod tests;
