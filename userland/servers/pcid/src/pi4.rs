// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! BCM2711 PCIe root-complex bring-up and VL805 enumeration for `pcid`.
//!
//! The Pi 4 has no ACPI MCFG window. Its firmware tree describes the PCIe controller under
//! `/scb/pcie@7d500000` with an outbound memory range, an inbound DMA range and an interrupt-map
//! routing INTA..INTD to GIC SPIs. The controller exposes BCMstb indirect config registers at
//! `0x9000`/`0x8000`, so this module programs the bridge, assigns the VL805 BAR inside the
//! outbound window, and snapshots each function's config page for the `pci:` scheme.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_driver::MmioRegion;
use raven_fdt_lite::{Fdt, Node};
use raven_pci::bar::{self, BarKind};
use raven_pci::bdf::Bdf;
use raven_pci::config::{self, ConfigSpace, NO_DEVICE};
use raven_pci::indirect::{EXT_CFG_DATA, EXT_CFG_INDEX, index_word};
use raven_proto_dev::DeviceInfo;
use raven_scheme::Client;

const PAGE: usize = 4096;
const VL805_VENDOR: u16 = 0x1106;
const VL805_DEVICE: u16 = 0x3483;

/// Direct serial diagnostic line, visible after the boot console handoff.
pub fn trace(message: &str) {
    let _ = raven_rt::debug_write(message.as_bytes());
    let _ = raven_rt::debug_write(b"\n");
}

// BCM2711 PCIe controller registers (NetBSD bcm2838_pcie.h / FreeBSD bcm2838_pci.c).
const RC_CLASS: u32 = 0x043c;
const RC_ENDIAN: u32 = 0x0188;
const RC_ASPM_CAP: u32 = 0x04dc;
const MISC_CTRL: u32 = 0x4008;
const MEM_WIN0_LO: u32 = 0x400c;
const MEM_WIN0_HI: u32 = 0x4010;
const RC_BAR1_CONFIG_LO: u32 = 0x402c;
const RC_BAR1_CONFIG_HI: u32 = 0x4030;
const RC_BAR2_CONFIG_LO: u32 = 0x4034;
const RC_BAR2_CONFIG_HI: u32 = 0x4038;
const RC_BAR3_CONFIG_LO: u32 = 0x403c;
const RC_BAR3_CONFIG_HI: u32 = 0x4040;
const PCIE_STATUS: u32 = 0x4068;
const PCIE_STATUS_PHYLINKUP: u32 = 1 << 4;
const PCIE_STATUS_DL_ACTIVE: u32 = 1 << 5;
const PCIE_STATUS_ROOT_COMPLEX: u32 = 1 << 7;
const PCIE_REVISION: u32 = 0x406c;
const MEM_WIN0_BASE_LIMIT: u32 = 0x4070;
const MEM_WIN0_BASE_HI: u32 = 0x4080;
const MEM_WIN0_LIMIT_HI: u32 = 0x4084;
const HARD_DEBUG: u32 = 0x4204;
const HARD_DEBUG_SERDES_IDDQ: u32 = 1 << 27;
const HARD_DEBUG_CLKREQ: u32 = 1 << 1;
const SW_INIT_1: u32 = 0x9210;
const SW_INIT_INIT: u32 = 1 << 1;
const SW_INIT_PERST: u32 = 1 << 0;
const CONFIG_OFFSET_MAX: u16 = 0xFFC;

const MISC_SCB_ACCESS_EN: u32 = 1 << 12;
const MISC_CFG_READ_UR: u32 = 1 << 13;
const MISC_MAX_BURST_MASK: u32 = 0x3 << 20;
const MISC_SCB0_SIZE_MASK: u32 = 0x1f << 27;
/// `brcm_pcie_encode_ibar_size(4 GiB)`: log2(4096 MiB) - 15 = 17.
const SCB0_SIZE_4G: u32 = 17;

/// The Pi 4 PCIe resources discovered from the firmware device tree.
#[derive(Clone, Copy, Debug)]
pub struct Pi4Info {
    pub controller_base: u64,
    pub controller_len: u64,
    pub outbound_pci_base: u64,
    pub outbound_cpu_base: u64,
    pub outbound_size: u64,
    /// GIC INTIDs for INTA..INTD, zero when not routed.
    pub irq_intids: [u32; 4],
}

/// The functions found behind the BCM2711 root complex.
pub struct Pi4Enumeration {
    pub devices: Vec<DeviceInfo>,
    pub sizes: Vec<[u64; 6]>,
    pub configs: Vec<Vec<u8>>,
}

/// Discover the Pi 4 PCIe controller description from the live firmware DTB.
pub fn discover(dtb: &[u8]) -> Option<Pi4Info> {
    let fdt = Fdt::parse(dtb).ok()?;
    let node = fdt.find_compatible(&["brcm,bcm2711-pcie"])?;
    let (controller_base, controller_len) = node.reg_translated().next()?;
    if controller_len == 0 {
        return None;
    }
    let (outbound_pci_base, outbound_cpu_base, outbound_size) = parse_outbound(&node)?;
    let root = fdt.root()?;
    let mut irq_intids = [0u32; 4];
    for (index, slot) in irq_intids.iter_mut().enumerate() {
        *slot = parse_interrupt_map(&fdt, &root, &node, (index + 1) as u32).unwrap_or(0);
    }
    Some(Pi4Info {
        controller_base,
        controller_len,
        outbound_pci_base,
        outbound_cpu_base,
        outbound_size,
        irq_intids,
    })
}

/// Translate a BAR address on the PCI bus to the CPU physical address through the outbound window.
pub fn translate_bar(info: &Pi4Info, pci_address: u64) -> Option<u64> {
    let offset = pci_address.checked_sub(info.outbound_pci_base)?;
    if offset >= info.outbound_size {
        return None;
    }
    info.outbound_cpu_base.checked_add(offset)
}

fn parse_outbound(node: &Node<'_>) -> Option<(u64, u64, u64)> {
    let child_cells = node.address_cells();
    let parent_cells = node.parent().map_or(2, |parent| parent.address_cells());
    let size_cells = node.size_cells();
    if child_cells == 0 || child_cells > 3 || parent_cells > 2 || size_cells > 2 {
        return None;
    }
    let mut cells = node.cells("ranges", 4);
    loop {
        let (flags, pci_base) = if child_cells == 3 {
            let flags = cells.next()?;
            let high = cells.next()?;
            let low = cells.next()?;
            (flags, (high << 32) | low)
        } else {
            (0, read_cells(&mut cells, child_cells)?)
        };
        let cpu_base = read_cells(&mut cells, parent_cells)?;
        let size = read_cells(&mut cells, size_cells)?;
        if size == 0 {
            continue;
        }
        let space = (flags >> 24) & 0x3;
        if space == 2 || space == 3 {
            return Some((pci_base, cpu_base, size));
        }
    }
}

fn parse_interrupt_map(_fdt: &Fdt<'_>, root: &Node<'_>, node: &Node<'_>, pin: u32) -> Option<u32> {
    let child_cells = usize::try_from(node.address_cells()).ok()?;
    let interrupt_cells =
        usize::try_from(node.u32_property("#interrupt-cells").unwrap_or(1)).ok()?;
    let entry_cells = child_cells.checked_add(interrupt_cells)?;
    if entry_cells == 0 || entry_cells > 4 {
        return None;
    }
    let mut mask = [0u64; 4];
    let mut mask_count = 0usize;
    for value in node.cells("interrupt-map-mask", 4) {
        if let Some(slot) = mask.get_mut(mask_count) {
            *slot = value;
            mask_count += 1;
        }
    }
    let mut target = [0u64; 4];
    if let Some(slot) = target.get_mut(entry_cells - 1) {
        *slot = u64::from(pin);
    }
    let mut cells = node.cells("interrupt-map", 4);
    loop {
        let mut child = [0u64; 4];
        for slot in child.iter_mut().take(entry_cells) {
            *slot = cells.next()?;
        }
        let phandle = cells.next()?;
        let parent = find_phandle(*root, phandle as u32)?;
        let parent_cells =
            usize::try_from(parent.u32_property("#interrupt-cells").unwrap_or(0)).ok()?;
        if parent_cells == 0 || parent_cells > 4 {
            return None;
        }
        let mut parent_spec = [0u64; 4];
        for slot in parent_spec.iter_mut().take(parent_cells) {
            *slot = cells.next()?;
        }
        let mut matches = true;
        for index in 0..mask_count.min(entry_cells) {
            let masked = (child[index] ^ target[index]) & mask[index];
            if masked != 0 {
                matches = false;
                break;
            }
        }
        if matches && parent_cells >= 2 {
            let kind = parent_spec[0];
            let number = parent_spec[1];
            let intid = if kind == 0 {
                number.checked_add(32)?
            } else if kind == 1 {
                number.checked_add(16)?
            } else {
                return None;
            };
            return u32::try_from(intid).ok();
        }
    }
}

fn find_phandle<'a>(node: Node<'a>, phandle: u32) -> Option<Node<'a>> {
    if node.u32_property("phandle") == Some(phandle)
        || node.u32_property("linux,phandle") == Some(phandle)
    {
        return Some(node);
    }
    for child in node.children() {
        if let Some(found) = find_phandle(child, phandle) {
            return Some(found);
        }
    }
    None
}

fn read_cells(cells: &mut impl Iterator<Item = u64>, count: u32) -> Option<u64> {
    let mut value = 0u64;
    let mut index = 0u32;
    while index < count {
        value = value.checked_shl(32)?.checked_add(cells.next()?)?;
        index = index.saturating_add(1);
    }
    Some(value)
}

/// Bring up the BCM2711 controller, assign the VL805 BAR and snapshot the bus-1 functions.
pub fn bring_up(root: Handle, info: &Pi4Info) -> Result<Pi4Enumeration, String> {
    let mut pcie = Pi4Pcie::map(root, info)?;
    pcie.initialize(info)?;
    let mut devices = Vec::new();
    let mut sizes = Vec::new();
    let mut configs = Vec::new();
    let mut bus = 1u8;
    while bus <= 1 {
        for slot in 0u8..32 {
            for function in 0u8..8 {
                let Ok(bdf) = Bdf::new(bus, slot, function) else {
                    continue;
                };
                if config::identity(&mut pcie, bdf).is_none() {
                    if function == 0 {
                        break;
                    }
                    continue;
                }
                let mut device = read_device(&mut pcie, bdf, info)?;
                let mut device_sizes = [0u64; 6];
                let mut bar_index = 0usize;
                while bar_index < 6 {
                    match bar::probe(&mut pcie, bdf, bar_index as u8) {
                        Ok(bar) => {
                            device_sizes[bar_index] = bar.size;
                            if device.vendor == VL805_VENDOR
                                && device.device == VL805_DEVICE
                                && bar_index == 0
                                && bar.is_memory()
                            {
                                let base = aligned_base(info.outbound_pci_base, bar.size)
                                    .ok_or_else(|| "no aligned PCIe BAR window".to_string())?;
                                let window_end = info
                                    .outbound_pci_base
                                    .checked_add(info.outbound_size)
                                    .ok_or_else(|| "PCIe outbound range overflow".to_string())?;
                                let bar_end = base
                                    .checked_add(bar.size)
                                    .ok_or_else(|| "PCIe BAR size overflow".to_string())?;
                                if base < info.outbound_pci_base || bar_end > window_end {
                                    return Err(format!(
                                        "VL805 BAR size {:#x} does not fit the outbound window",
                                        bar.size
                                    ));
                                }
                                bar::program(&mut pcie, bdf, &bar, base)
                                    .map_err(|error| format!("BAR0 program: {error}"))?;
                                let command = config::command(&mut pcie, bdf);
                                pcie.write16(bdf, 0x04, (command | 0x0006) & !(1 << 10));
                            }
                            if matches!(bar.kind, BarKind::Memory64) && bar_index < 5 {
                                bar_index += 1;
                            }
                        }
                        Err(error) => {
                            trace(&format!("pcid: pi4 BAR {bar_index} on {}: {error}", bdf));
                        }
                    }
                    bar_index += 1;
                }
                // Refresh the raw BAR words after assigning BAR0.
                device = read_device(&mut pcie, bdf, info)?;
                if device.vendor == VL805_VENDOR && device.device == VL805_DEVICE {
                    let mut raw = pcie.read32(bdf, 0x50);
                    trace(&format!(
                        "pcid: pi4 vl805 BAR0={:#x} fw_raw={:#x}",
                        device.bars[0] & !0xf,
                        raw
                    ));
                    if raw == 0 || raw == 0xffff_ffff {
                        let address = (u32::from(bdf.bus()) << 20)
                            | (u32::from(bdf.device()) << 15)
                            | (u32::from(bdf.function()) << 12);
                        trace(&format!(
                            "pcid: pi4 vl805 firmware missing; requesting reset addr={address:#x}"
                        ));
                        match request_xhci_reset(address) {
                            Ok(()) => {
                                let mut tries = 0;
                                while (raw == 0 || raw == 0xffff_ffff) && tries < 50 {
                                    sleep_ms(10);
                                    raw = pcie.read32(bdf, 0x50);
                                    tries += 1;
                                }
                                trace(&format!("pcid: pi4 vl805 firmware after reset={:#x}", raw));
                            }
                            Err(error) => {
                                trace(&format!("pcid: pi4 vl805 reset request failed: {error}"))
                            }
                        }
                    }
                }
                let snapshot = read_config_page(&mut pcie, bdf);
                trace(&format!(
                    "pcid: device {} vendor={:#06x} device={:#06x} class={:#04x} subclass={:#04x} irq_line={} irq_pin={}",
                    device.name(),
                    device.vendor,
                    device.device,
                    device.class,
                    device.subclass,
                    device.interrupt_line,
                    device.interrupt_pin
                ));
                devices.push(device);
                sizes.push(device_sizes);
                configs.push(snapshot);
                if function == 0 && !pcie.read_header_multifunction(bdf) {
                    break;
                }
            }
        }
        bus += 1;
    }
    Ok(Pi4Enumeration {
        devices,
        sizes,
        configs,
    })
}

fn request_xhci_reset(address: u32) -> Result<(), String> {
    let client = Client::new();
    let path = format!("plat:xhci-reset/0x{address:06x}");
    let mut last = String::from("unavailable");
    for _ in 0..100 {
        match client.open(&path, 1) {
            Ok(handle) => {
                let mut reply = [0u8; 4];
                let result = client.read(handle, 0, &mut reply);
                let _ = client.close(handle);
                return match result {
                    Ok(4) => Ok(()),
                    Ok(count) => Err(format!("short reply {count}")),
                    Err(error) => Err(error.description().to_string()),
                };
            }
            Err(error) => {
                last = error.description().to_string();
                sleep_ms(10);
            }
        }
    }
    Err(format!("plat open: {last}"))
}

fn aligned_base(base: u64, size: u64) -> Option<u64> {
    if size == 0 || !size.is_power_of_two() {
        return None;
    }
    let mask = size - 1;
    base.checked_add(mask).map(|value| value & !mask)
}

fn read_device(pcie: &mut Pi4Pcie, bdf: Bdf, info: &Pi4Info) -> Result<DeviceInfo, String> {
    let id = config::identity(pcie, bdf).ok_or_else(|| format!("missing device {bdf}"))?;
    let class_word = pcie.read32(bdf, 0x08);
    let mut bars = [0u32; 6];
    for (index, bar) in bars.iter_mut().enumerate() {
        *bar = pcie.read32(bdf, 0x10 + (index as u16) * 4);
    }
    let interrupt_pin = pcie.read8(bdf, 0x3d);
    let interrupt_line = if (1..=4).contains(&interrupt_pin) {
        let intid = info.irq_intids[(interrupt_pin - 1) as usize];
        if intid == 0 {
            0xff
        } else {
            u8::try_from(intid).unwrap_or(0xff)
        }
    } else {
        0xff
    };
    Ok(DeviceInfo {
        bus: bdf.bus(),
        slot: bdf.device(),
        function: bdf.function(),
        class: (class_word >> 24) as u8,
        subclass: (class_word >> 16) as u8,
        prog_if: (class_word >> 8) as u8,
        revision: class_word as u8,
        vendor: id.vendor,
        device: id.device,
        bars,
        interrupt_line,
        interrupt_pin,
    })
}

fn read_config_page(pcie: &mut Pi4Pcie, bdf: Bdf) -> Vec<u8> {
    let mut snapshot = Vec::with_capacity(PAGE);
    let mut offset = 0u16;
    while offset < PAGE as u16 {
        snapshot.extend_from_slice(&pcie.read32(bdf, offset).to_le_bytes());
        offset = offset.saturating_add(4);
    }
    snapshot
}

struct Pi4Pcie {
    mmio: MmioRegion,
}

impl Pi4Pcie {
    fn map(root: Handle, info: &Pi4Info) -> Result<Self, String> {
        let length = usize::try_from(info.controller_len)
            .map_err(|_| "PCIe register window too large".to_string())?;
        let physical_base = info.controller_base & !0xfff;
        let in_page = usize::try_from(info.controller_base - physical_base)
            .map_err(|_| "PCIe register offset overflow".to_string())?;
        let total = in_page
            .checked_add(length)
            .ok_or_else(|| "PCIe register window overflow".to_string())?;
        let map_len = (total + PAGE - 1) & !(PAGE - 1);
        let handle = raven_rt::mmio_create(root, physical_base, map_len, 0)
            .map_err(|error| format!("PCIe mmio create: {}", error.description()))?;
        let window = raven_rt::map_mmio_mut(handle, map_len)
            .map_err(|error| format!("PCIe mmio map: {}", error.description()))?;
        let mmio = MmioRegion::with_offset(window, in_page, length)
            .map_err(|_| "PCIe register window offset".to_string())?;
        Ok(Self { mmio })
    }

    fn read_reg(&self, offset: u32) -> u32 {
        self.mmio.read_u32(offset as usize).unwrap_or(u32::MAX)
    }

    fn write_reg(&mut self, offset: u32, value: u32) -> Result<(), String> {
        self.mmio
            .write_u32(offset as usize, value)
            .map_err(|_| format!("PCIe register write {offset:#x}"))
    }

    fn rmw(&mut self, offset: u32, clear: u32, set: u32) -> Result<(), String> {
        let value = self.read_reg(offset);
        self.write_reg(offset, (value & !clear) | set)
    }

    fn read_header_multifunction(&mut self, bdf: Bdf) -> bool {
        self.read_u8_checked(bdf, 0x0e) & 0x80 != 0
    }

    fn read_u8_checked(&mut self, bdf: Bdf, offset: u16) -> u8 {
        let word = self.read_u32_bdf(bdf, offset & !3);
        (word >> ((offset & 3) * 8)) as u8
    }

    fn read_u32_bdf(&mut self, bdf: Bdf, offset: u16) -> u32 {
        if !config_target(bdf, offset) {
            return NO_DEVICE;
        }
        let _ = self.write_reg(EXT_CFG_INDEX, index_word(bdf));
        let register = if bdf.bus() == 0 {
            u32::from(offset & 0xffc)
        } else {
            EXT_CFG_DATA + u32::from(offset & 0xffc)
        };
        self.read_reg(register)
    }

    fn initialize(&mut self, info: &Pi4Info) -> Result<(), String> {
        // Assert bridge reset and PERST#, then let the SerDes leave IDDQ.
        self.rmw(SW_INIT_1, 0, SW_INIT_INIT | SW_INIT_PERST)?;
        sleep_ms(100);
        self.rmw(SW_INIT_1, SW_INIT_INIT, 0)?;
        sleep_ms(100);
        self.rmw(HARD_DEBUG, HARD_DEBUG_SERDES_IDDQ, 0)?;
        sleep_ms(100);
        let revision = self.read_reg(PCIE_REVISION);
        trace(&format!(
            "pcid: pi4 pcie controller base={:#x} len={:#x} rev={:#x}",
            info.controller_base,
            info.controller_len,
            revision & 0xffff
        ));

        // Inbound viewport: 4 GiB power-of-two window from PCI address 0 -> CPU memory 0.
        let mut misc = self.read_reg(MISC_CTRL);
        misc &= !MISC_MAX_BURST_MASK;
        misc &= !MISC_SCB0_SIZE_MASK;
        misc |= MISC_SCB_ACCESS_EN | MISC_CFG_READ_UR | (SCB0_SIZE_4G << 27);
        self.write_reg(MISC_CTRL, misc)?;
        self.write_reg(RC_BAR1_CONFIG_LO, 0)?;
        self.write_reg(RC_BAR1_CONFIG_HI, 0)?;
        self.write_reg(RC_BAR2_CONFIG_LO, SCB0_SIZE_4G)?;
        self.write_reg(RC_BAR2_CONFIG_HI, 0)?;
        self.write_reg(RC_BAR3_CONFIG_LO, 0)?;
        self.write_reg(RC_BAR3_CONFIG_HI, 0)?;

        // Outbound window 0 maps CPU address range to PCI memory space.
        let end = info
            .outbound_cpu_base
            .checked_add(info.outbound_size)
            .and_then(|value| value.checked_sub(1))
            .ok_or_else(|| "PCIe outbound range overflow".to_string())?;
        let cpu_low = (((info.outbound_cpu_base >> 16) & 0xfff0) | (end & 0xfff0_0000)) as u32;
        self.write_reg(MEM_WIN0_LO, info.outbound_pci_base as u32)?;
        self.write_reg(MEM_WIN0_HI, (info.outbound_pci_base >> 32) as u32)?;
        self.write_reg(MEM_WIN0_BASE_LIMIT, cpu_low)?;
        self.write_reg(
            MEM_WIN0_BASE_HI,
            ((info.outbound_cpu_base >> 32) & 0xff) as u32,
        )?;
        self.write_reg(MEM_WIN0_LIMIT_HI, ((end >> 32) & 0xff) as u32)?;

        // Release PERST# and wait for the data link.
        self.rmw(SW_INIT_1, SW_INIT_PERST, 0)?;
        sleep_ms(100);
        let mut status = 0u32;
        for _ in 0..200 {
            status = self.read_reg(PCIE_STATUS);
            if link_ready(status) {
                break;
            }
            sleep_ms(1);
        }
        if !link_ready(status) {
            return Err(format!(
                "PCIe link not ready (status={status:#x} rev={:#x})",
                revision & 0xffff
            ));
        }
        if status & PCIE_STATUS_ROOT_COMPLEX == 0 {
            return Err(format!(
                "PCIe controller not in root-complex mode ({status:#x})"
            ));
        }
        trace(&format!("pcid: pi4 pcie link up status={status:#x}"));

        // Advertise L0s/L1, present the root port as a PCIe-PCIe bridge and gate CLKREQ#.
        self.rmw(RC_ASPM_CAP, 0x3 << 10, 0x3 << 10)?;
        self.rmw(RC_CLASS, 0x00ff_ffff, 0x0006_0400)?;
        self.rmw(RC_ENDIAN, 0x0000_000c, 0)?;
        self.rmw(HARD_DEBUG, 0, HARD_DEBUG_CLKREQ)?;

        // Configure the root port bridge window and bus numbers.
        let root = Bdf::new(0, 0, 0).map_err(|_| "invalid root BDF".to_string())?;
        let command = (self.read16_bdf(root, 0x04) | 0x0006) & !(1 << 10);
        self.write16_bdf(root, 0x04, command);
        self.write32_bdf(root, 0x18, 0x0001_0100);
        let mem_base = ((info.outbound_pci_base >> 16) & 0xfff0) as u16;
        let window_end = info
            .outbound_pci_base
            .checked_add(info.outbound_size)
            .and_then(|value| value.checked_sub(1))
            .ok_or_else(|| "PCIe outbound range overflow".to_string())?;
        let mem_limit = ((window_end >> 16) & 0xfff0) as u16 | 0x000f;
        let window = u32::from(mem_base) | (u32::from(mem_limit) << 16);
        self.write32_bdf(root, 0x20, window);
        self.write32_bdf(root, 0x24, window);
        Ok(())
    }

    fn read16_bdf(&mut self, bdf: Bdf, offset: u16) -> u16 {
        let word = self.read_u32_bdf(bdf, offset & !3);
        if offset & 2 == 0 {
            word as u16
        } else {
            (word >> 16) as u16
        }
    }

    fn write16_bdf(&mut self, bdf: Bdf, offset: u16, value: u16) {
        let aligned = offset & !3;
        let old = self.read_u32_bdf(bdf, aligned);
        let shift = u32::from(offset & 2) * 8;
        let mask = 0xffff_u32 << shift;
        let new = (old & !mask) | (u32::from(value) << shift);
        let _ = self.write32_bdf_raw(bdf, aligned, new);
    }

    fn write32_bdf(&mut self, bdf: Bdf, offset: u16, value: u32) {
        let _ = self.write32_bdf_raw(bdf, offset, value);
    }

    fn write32_bdf_raw(&mut self, bdf: Bdf, offset: u16, value: u32) -> Result<(), String> {
        if !config_target(bdf, offset) {
            return Ok(());
        }
        self.write_reg(EXT_CFG_INDEX, index_word(bdf))?;
        let register = if bdf.bus() == 0 {
            u32::from(offset & 0xffc)
        } else {
            EXT_CFG_DATA + u32::from(offset & 0xffc)
        };
        self.write_reg(register, value)
    }
}

impl ConfigSpace for Pi4Pcie {
    fn read32(&mut self, bdf: Bdf, offset: u16) -> u32 {
        self.read_u32_bdf(bdf, offset)
    }

    fn write32(&mut self, bdf: Bdf, offset: u16, value: u32) {
        let _ = self.write32_bdf_raw(bdf, offset, value);
    }
}

fn config_target(bdf: Bdf, offset: u16) -> bool {
    offset <= CONFIG_OFFSET_MAX && (bdf.bus() != 0 || (bdf.device() == 0 && bdf.function() == 0))
}

fn link_ready(status: u32) -> bool {
    let required = PCIE_STATUS_PHYLINKUP | PCIE_STATUS_DL_ACTIVE;
    status & required == required
}

fn sleep_ms(milliseconds: u64) {
    let _ = raven_rt::nanosleep(milliseconds.saturating_mul(1_000_000));
}

/// Kept so the public helper compiles under clippy's unused warning if callers stop using it.
#[allow(dead_code)]
pub fn describe(error: Errno) -> String {
    error.description().to_string()
}
