// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Platform resource selection for `devd`.
//!
//! A platform driver manifest declares the same selectors as a PCI driver: `bar=<n>` (or
//! `mmio=<n>,<n>,...`) selects `reg` windows and `resources=dma+irq` asks for a DMA buffer and the
//! device's first GIC interrupt. The selection is pure; the caller creates exactly the handles in
//! the returned plan and transfers them to the child. Nothing outside the selected windows, buffer
//! or interrupt is created.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::dtb::{DeviceSpec, GicInterrupt, RegWindow};

/// Default DMA buffer size for a platform function.
pub const PLATFORM_DMA_LEN: usize = 1024 * 1024;

/// Platform page size for MMIO rounding and DMA alignment.
pub const PLATFORM_PAGE_SIZE: usize = 4096;

/// The selectors parsed from a driver manifest entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchArgs {
    /// Selected `reg` indices, in declaration order.
    pub bars: Vec<usize>,
    /// Requested virtio device ID (`device_id=N`); `None` keeps the first-node rule.
    pub device_id: Option<u32>,
    /// Request a DMA buffer.
    pub dma: bool,
    /// Request the first GIC interrupt.
    pub irq: bool,
    /// DMA buffer size in bytes.
    pub dma_len: usize,
    /// Tokens passed through to the driver.
    pub rest: Vec<String>,
}

/// The resources one platform launch will create.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformPlan {
    /// Selected `reg` indices, in declaration order.
    pub bars: Vec<usize>,
    /// Selected MMIO windows from the device tree, parallel to `bars`.
    pub regs: Vec<RegWindow>,
    /// Requested DMA buffer length.
    pub dma: Option<usize>,
    /// Requested GIC interrupt.
    pub irq: Option<GicInterrupt>,
    /// Tokens passed through to the driver.
    pub rest: Vec<String>,
}

/// One capability transferred to a platform driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grant {
    /// The selected `reg` window, mapped read/write.
    Bar {
        /// `reg` index, passed as `bar=<n>`.
        index: usize,
        /// CPU physical base from the device tree.
        base: u64,
        /// Window length in bytes.
        size: u64,
    },
    /// A device-visible DMA buffer.
    Dma {
        /// Requested length in bytes.
        len: usize,
    },
    /// The device's first GIC interrupt.
    Irq {
        /// GIC INTID (SPI or PPI base included).
        intid: u32,
    },
}

impl PlatformPlan {
    /// Only the Pi 4 B platform owner can configure the verified worker groups.
    /// The firmware tree reports the legacy 0xb4 GPIO extent. BCM2711's pull
    /// registers at 0xe8/0xec are in the same exclusively held MMIO page.
    pub fn radio_pins(&mut self, sdio: bool, aux: Option<crate::dtb::AuxWiring>) -> bool {
        let mode = match (sdio, aux.is_some()) {
            (true, true) => "pi4-pins=both",
            (true, false) => "pi4-pins=sdio",
            (false, true) => "pi4-pins=aux",
            (false, false) => return false,
        };
        if self.regs
            != [
                RegWindow {
                    base: 0xfe00_b880,
                    size: 0x40,
                },
                RegWindow {
                    base: 0xfe20_0000,
                    size: 0xb4,
                },
            ]
            || self.rest != ["mailbox=3:64", "gpio=4:180", "dma=5:256"]
            || self.irq.is_some()
            || self.dma.is_none()
        {
            return false;
        }
        self.rest[1] = "gpio=4:240".into();
        self.rest.push(mode.into());
        if let Some(aux) = aux {
            let gpio = aux.shutdown;
            self.rest.push(alloc::format!(
                "bt-shutdown={}:{}",
                gpio.offset(),
                gpio.flags()
            ));
            self.rest.push(alloc::format!("aux=6:{}", aux.mmio.size));
            self.rest.push("aux-irq=7".into());
        }
        aux.is_some()
    }

    /// The child argv tokens after the executable name.
    ///
    /// The first window keeps the existing `bar`/`bar_size` tokens. Additional windows are
    /// identified by the handle order (bars, then DMA, then IRQ); a driver that needs named
    /// handles declares their slot numbers in its manifest `rest` tokens.
    #[must_use]
    pub fn tokens(&self) -> Vec<String> {
        let mut tokens = Vec::with_capacity(self.rest.len() + self.bars.len() + 3);
        tokens.extend(self.rest.iter().cloned());
        if let Some((index, reg)) = self.bars.first().zip(self.regs.first()) {
            tokens.push(format!("bar={index}"));
            tokens.push(format!("bar_size={}", reg.size));
            // The kernel maps the page containing the device window; the driver needs the
            // in-page offset to reach the first register (S792/S85i-VIRTIO).
            tokens.push(format!(
                "bar_offset={}",
                reg.base & (PLATFORM_PAGE_SIZE as u64 - 1)
            ));
        }
        if let Some(len) = self.dma {
            tokens.push(format!("dma={len}"));
        }
        if let Some(irq) = self.irq {
            tokens.push(format!("irq={}", irq.intid()));
        }
        tokens
    }

    /// The capabilities to create and transfer, in child handle order.
    ///
    /// Every selected MMIO window comes first in declaration order, then the DMA buffer when
    /// requested, then the interrupt. A fresh child has handles 0 (self), 1 (initfs) and 2
    /// (namespace), so a three-window driver with DMA receives slots 3, 4, 5 and 6. The PCI path
    /// also transfers a configuration page, so its slot numbers differ.
    #[must_use]
    pub fn grants(&self) -> Vec<Grant> {
        let mut grants = Vec::with_capacity(self.bars.len() + 2);
        for (index, reg) in self.bars.iter().zip(self.regs.iter()) {
            grants.push(Grant::Bar {
                index: *index,
                base: reg.base,
                size: reg.size,
            });
        }
        if let Some(len) = self.dma {
            grants.push(Grant::Dma { len });
        }
        if let Some(irq) = self.irq {
            grants.push(Grant::Irq { intid: irq.intid() });
        }
        grants
    }
}

/// Why a platform resource request cannot be satisfied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformError {
    /// The driver manifest has an unknown selector or bad number.
    BadArgument,
    /// The matched MAC has no usable PHY connection.
    GenetPhy(raven_genet::dtb::DtbError),
    /// The selected `reg` index is outside the device's windows.
    BarOutOfRange(usize),
    /// The same `reg` index was selected more than once.
    DuplicateWindow(usize),
    /// `resources=irq` was requested but the device has no GIC interrupt.
    MissingInterrupt,
    /// SPI 126 is already the root storage interrupt on BCM2711.
    SharedStorageInterrupt,
    /// AUX is shared with the two SPI devices on the same MMIO page.
    SharedAux,
    /// The requested DMA length is zero or cannot be represented.
    BadDmaLength,
}

impl core::fmt::Display for PlatformError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadArgument => formatter.write_str("invalid platform driver argument"),
            Self::GenetPhy(error) => write!(formatter, "GENET: {error}"),
            Self::SharedAux => formatter.write_str("AUX UART needs a mediated platform handle"),
            Self::SharedStorageInterrupt => {
                formatter.write_str("SDIO requires source isolation on the shared EMMC2 interrupt")
            }
            Self::BarOutOfRange(index) => write!(formatter, "platform bar{index} does not exist"),
            Self::DuplicateWindow(index) => write!(formatter, "platform bar{index} selected twice"),
            Self::MissingInterrupt => {
                formatter.write_str("platform driver asked for an IRQ but the node has none")
            }
            Self::BadDmaLength => formatter.write_str("platform DMA length is zero or too large"),
        }
    }
}

/// Restricted resources for one trusted platform worker. No DMA, disk
/// registers, PL011 or generic radio driver is part of this grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadioWorker {
    /// Platform worker mode, selected by devd.
    pub mode: &'static str,
    /// One platform-owned page.
    pub base: u64,
    /// Request the SDIO source of the already claimed MMC interrupt.
    pub mmc_irq: bool,
}

/// Only used for a live firmware tree after the disk takes its shared source.
pub fn sdio_worker(opt_in: bool, wired: bool, shared_disk: bool) -> Option<RadioWorker> {
    (opt_in && wired && shared_disk).then_some(RadioWorker {
        mode: "sdio-probe",
        base: 0xfe30_0000,
        mmc_irq: true,
    })
}

/// Exclusive SDIO owner for the hosted NetBSD `bwfm` driver on a live tree
/// after EMMC2 claims the shared disk interrupt.
pub fn sdio_wifi_worker(opt_in: bool, wired: bool, shared_disk: bool) -> Option<RadioWorker> {
    (opt_in && wired && shared_disk).then_some(RadioWorker {
        mode: "bwfm",
        base: 0xfe30_0000,
        mmc_irq: true,
    })
}

/// Only onboard SDIO and the AUX mini-UART are optional. Never classify
/// EMMC2 or the PL011 console as optional based on a driver name.
pub fn optional_radio(device: &DeviceSpec) -> bool {
    device
        .first_reg()
        .is_some_and(|reg| matches!(reg.base, 0xfe30_0000 | 0xfe21_5040))
}

/// Parse the platform driver selectors.
///
/// `bar=N` and `mmio=N,N,...` select `reg` windows in declaration order; with no selector the
/// first window is used. `resources=dma+irq` is the PCI shape; `dma`/`irq` bare tokens are also
/// accepted, and `dma_size=N` sets the buffer length. Every other token is forwarded to the child.
pub fn parse_args(args: &[String]) -> Result<LaunchArgs, PlatformError> {
    let mut parsed = LaunchArgs {
        bars: Vec::new(),
        device_id: None,
        dma: false,
        irq: false,
        dma_len: PLATFORM_DMA_LEN,
        rest: Vec::with_capacity(args.len()),
    };
    for argument in args {
        if ["pi4-pins=", "bt-shutdown=", "aux=", "aux-irq="]
            .iter()
            .any(|key| argument.starts_with(key))
        {
            return Err(PlatformError::BadArgument);
        }
        if let Some(value) = argument.strip_prefix("device_id=") {
            let id: u32 = value.parse().map_err(|_| PlatformError::BadArgument)?;
            if id == 0 || parsed.device_id.replace(id).is_some() {
                return Err(PlatformError::BadArgument);
            }
            continue;
        }
        if let Some(value) = argument.strip_prefix("bar=") {
            parsed
                .bars
                .push(value.parse().map_err(|_| PlatformError::BadArgument)?);
            continue;
        }
        if let Some(value) = argument.strip_prefix("mmio=") {
            if value.is_empty() {
                return Err(PlatformError::BadArgument);
            }
            for part in value.split(',') {
                if part.is_empty() {
                    return Err(PlatformError::BadArgument);
                }
                parsed
                    .bars
                    .push(part.parse().map_err(|_| PlatformError::BadArgument)?);
            }
            continue;
        }
        if let Some(value) = argument.strip_prefix("dma_size=") {
            parsed.dma_len = value.parse().map_err(|_| PlatformError::BadArgument)?;
            if parsed.dma_len == 0 {
                return Err(PlatformError::BadDmaLength);
            }
            continue;
        }
        if let Some(value) = argument.strip_prefix("resources=") {
            if value == "none" {
                parsed.dma = false;
                parsed.irq = false;
            } else {
                for part in value.split('+') {
                    match part {
                        "dma" => parsed.dma = true,
                        "irq" => parsed.irq = true,
                        _ => return Err(PlatformError::BadArgument),
                    }
                }
            }
            continue;
        }
        match argument.as_str() {
            "dma" => parsed.dma = true,
            "irq" => parsed.irq = true,
            _ => parsed.rest.push(argument.clone()),
        }
    }
    Ok(parsed)
}

/// Select the resource plan for `device`.
///
/// # Errors
///
/// Returns a [`PlatformError`] when a selector is malformed or the device cannot satisfy it. The
/// caller must not create any handle after this fails.
pub fn plan(device: &DeviceSpec, args: &[String]) -> Result<PlatformPlan, PlatformError> {
    let parsed = parse_args(args)?;
    let bars = if parsed.bars.is_empty() {
        vec![0]
    } else {
        parsed.bars
    };
    let mut regs = Vec::with_capacity(bars.len());
    for (position, bar) in bars.iter().enumerate() {
        if bars[..position].contains(bar) {
            return Err(PlatformError::DuplicateWindow(*bar));
        }
        let reg = device
            .regs
            .get(*bar)
            .copied()
            .ok_or(PlatformError::BarOutOfRange(*bar))?;
        // Check every mapped page, including secondary BARs and aliases.
        // Omitting the IRQ property cannot make a polled BAR safe.
        let overlaps = |page| reg.base < page + 4096 && reg.base.saturating_add(reg.size) > page;
        if overlaps(0xfe30_0000) {
            return Err(PlatformError::SharedStorageInterrupt);
        }
        if overlaps(0xfe21_5000) {
            return Err(PlatformError::SharedAux);
        }
        regs.push(reg);
    }
    let irq = if parsed.irq {
        Some(
            *device
                .interrupts
                .first()
                .ok_or(PlatformError::MissingInterrupt)?,
        )
    } else {
        None
    };
    let dma = if parsed.dma {
        // `dma_alloc` accepts whole pages only; round up here so the grant, the generated token
        // and the kernel's `dma_info.len` all describe the same buffer.
        let length = parsed
            .dma_len
            .checked_add(PLATFORM_PAGE_SIZE - 1)
            .ok_or(PlatformError::BadDmaLength)?
            & !(PLATFORM_PAGE_SIZE - 1);
        if length == 0 {
            return Err(PlatformError::BadDmaLength);
        }
        Some(length)
    } else {
        None
    };
    // The hosted driver uses the first occurrence of each argument.
    // Bind PHY selection to the granted MAC regardless of executable name.
    let mut rest = parsed.rest;
    if let Some(connection) = device.genet_phy {
        if bars != [0]
            || rest
                .iter()
                .any(|arg| arg.starts_with("phy=") || arg.starts_with("phy_mode="))
        {
            return Err(PlatformError::BadArgument);
        }
        let phy = connection.map_err(PlatformError::GenetPhy)?;
        rest.push(format!("phy={}", phy.address));
        rest.push(format!("phy_mode={}", phy.mode.as_str()));
    }
    Ok(PlatformPlan {
        bars,
        regs,
        dma,
        irq,
        rest,
    })
}

#[cfg(test)]
#[path = "platform_ut.rs"]
mod tests;
