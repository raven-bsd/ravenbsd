// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Checked contiguous DMA translation. NetBSD arm32 bus_dma.c uses
//! `paddr - dr_sysbase + dr_busbase` within the selected range.

#[cfg(any(target_arch = "aarch64", test))]
extern crate alloc;
#[cfg(any(target_arch = "aarch64", test))]
use alloc::vec::Vec;

#[cfg(any(target_arch = "aarch64", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DmaSelection {
    Fallback,
    Identity,
    Windows(Vec<DmaRange>),
    Invalid,
}

#[cfg(any(target_arch = "aarch64", test))]
impl DmaSelection {
    pub fn from_ranges(value: Result<Option<Vec<DmaRange>>, ()>) -> Self {
        match value {
            Ok(None) => Self::Fallback,
            Ok(Some(ranges)) if ranges.is_empty() => Self::Identity,
            Ok(Some(ranges)) => Self::Windows(ranges),
            Err(()) => Self::Invalid,
        }
    }

    pub fn ranges(&self, fallback: DmaRange) -> Option<Vec<DmaRange>> {
        match self {
            Self::Fallback => Some(alloc::vec![fallback]),
            Self::Identity => Some(alloc::vec![DmaRange::IDENTITY]),
            Self::Windows(ranges) => Some(ranges.clone()),
            Self::Invalid => None,
        }
    }
}

/// Last successful mapping per launcher process. An unmatched mapping clears
/// the old selection; buffers retain their own translation independently.
#[cfg(any(target_arch = "aarch64", test))]
pub struct DmaHints(Vec<(u64, DmaSelection)>);

#[cfg(any(target_arch = "aarch64", test))]
impl DmaHints {
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn set(&mut self, pid: u64, selection: DmaSelection) {
        self.0.retain(|(id, _)| *id != pid);
        if selection != DmaSelection::Fallback {
            self.0.push((pid, selection));
        }
    }

    pub fn get(&self, pid: u64) -> DmaSelection {
        self.0
            .iter()
            .find(|(id, _)| *id == pid)
            .map_or(DmaSelection::Fallback, |(_, value)| value.clone())
    }
}
/// One device-visible range in the CPU physical address space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaRange {
    pub cpu_base: u64,
    pub bus_base: u64,
    pub size: u128,
}

impl DmaRange {
    pub const IDENTITY: Self = Self {
        cpu_base: 0,
        bus_base: 0,
        size: 1u128 << 64,
    };

    #[cfg(any(target_arch = "aarch64", test))]
    pub fn new(cpu_base: u64, bus_base: u64, size: u64) -> Option<Self> {
        let size = u128::from(size);
        let end = 1u128 << 64;
        if size == 0
            || u128::from(cpu_base).checked_add(size)? > end
            || u128::from(bus_base).checked_add(size)? > end
        {
            return None;
        }
        Some(Self {
            cpu_base,
            bus_base,
            size,
        })
    }

    /// Complete pages addressable with this mask. Both CPU and bus starts
    /// must satisfy alignment; incompatible translations cannot be allocated.
    pub fn allocation_bounds(self, mask_bits: u32, align: u64) -> Option<(u64, u64)> {
        if !(1..=64).contains(&mask_bits)
            || align < 4096
            || !align.is_power_of_two()
            || self.cpu_base.checked_rem(align)? != self.bus_base.checked_rem(align)?
        {
            return None;
        }
        let bus_end = u128::from(self.bus_base)
            .checked_add(self.size)?
            .min(1u128.checked_shl(mask_bits)?);
        let available = bus_end.checked_sub(u128::from(self.bus_base))?;
        let cpu_end = u128::from(self.cpu_base).checked_add(available)?;
        let min = u128::from(self.cpu_base).checked_add(4095)? / 4096;
        let max = cpu_end / 4096;
        if min >= max {
            return None;
        }
        Some((u64::try_from(min).ok()?, u64::try_from(max).ok()?))
    }

    pub fn translate(self, physical: u64, len: u64) -> Option<u64> {
        let offset = physical.checked_sub(self.cpu_base)?;
        if len == 0 || u128::from(offset).checked_add(u128::from(len))? > self.size {
            return None;
        }
        self.bus_base.checked_add(offset)
    }

    // Kept only for the established boot diagnostic format, not translation.
    pub fn diagnostic_offset(self) -> u64 {
        self.bus_base.wrapping_sub(self.cpu_base)
    }

    pub fn diagnostic_end(self) -> u64 {
        u64::try_from(u128::from(self.bus_base).saturating_add(self.size)).unwrap_or(u64::MAX)
    }
}
