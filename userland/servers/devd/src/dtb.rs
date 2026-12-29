// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Device-tree platform-device discovery.
//!
//! `devd` reads the platform bus from the firmware device tree. This module turns the flattened
//! tree into [`DeviceSpec`] values with CPU physical `reg` windows, the inherited DMA windows and
//! the GIC interrupt numbers; [`match_drivers`] then binds `/etc/drivers.toml` entries by their
//! `compatible` string.
//!
//! The parser allocates only the device list; the FDT itself is borrowed for the call. A node
//! outside every parent `ranges` window is an error rather than a silently skipped device, so a
//! bad tree cannot produce a driver bound to the wrong address.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use raven_fdt_lite::{DmaWindow, Fdt, FdtError, Node};
use raven_pi4::bluetooth::ShutdownGpio;

/// Deepest node nesting the walk accepts; real trees are far shallower.
const MAX_DEPTH: usize = 32;

/// Only legacy full channels have independent SPIs on BCM2711.
pub(crate) fn audio_channels(mask: u32, irqs: &[GicInterrupt]) -> u8 {
    let mut eligible = 0;
    for n in 0u8..7 {
        if mask & (1 << n) != 0
            && irqs.get(n as usize)
                == Some(&GicInterrupt {
                    kind: InterruptKind::Spi,
                    number: 80 + u32::from(n),
                    trigger: 4,
                })
        {
            eligible |= 1 << n;
        }
    }
    eligible
}

/// Read only firmware-approved full channels. Never reset an occupied channel.
pub fn idle_audio_channel(mask: u8, mut read: impl FnMut(usize) -> Option<u32>) -> Option<u8> {
    use raven_pwm::registers::*;
    const WAITING_FOR_WRITES: u32 = 1 << 6;
    const BUSY: u32 =
        DMA_CS_RESET | DMA_CS_ABORT | DMA_CS_ERROR | WAITING_FOR_WRITES | DMA_CS_ACTIVE;
    (0u8..7).rev().find(|&n| {
        mask & (1 << n) != 0
            && read(usize::from(n) * DMA_CHANNEL_STRIDE).is_some_and(|cs| cs & BUSY == 0)
    })
}

/// Require the firmware's live PWM1 overlay and exclusive use of the shared PWM clock.
pub fn pi4_audio(blob: &[u8]) -> Option<u8> {
    let fdt = Fdt::parse(blob).ok()?;
    if fdt.root()?.property_str("compatible")? != raven_pi4::radio::PI4_B
        || fdt.find_node("/soc/sound")?.property_str("status")? != "disabled"
        || fdt.find_node("/soc/pwm@7e20c000")?.property_str("status")? != "disabled"
    {
        return None;
    }
    let dma_path = "/soc/dma-controller@7e007000";
    for (path, compat, base, size) in [
        ("/soc/pwm@7e20c800", "brcm,bcm2835-pwm", 0xfe20_c800, 0x28),
        (
            "/soc/cprman@7e101000",
            "brcm,bcm2711-cprman",
            0xfe10_1000,
            0x2000,
        ),
        (dma_path, "brcm,bcm2835-dma", 0xfe00_7000, 0xb00),
    ] {
        let node = fdt.find_node(path)?;
        if !matches!(node.property_str("status"), None | Some("ok" | "okay"))
            || !node.compatible_with(compat)
            || decode_regs(node).ok()? != [RegWindow { base, size }]
        {
            return None;
        }
    }
    let pwm = fdt.find_node("/soc/pwm@7e20c800")?;
    let pins = find_phandle(&fdt, pwm.u32_property("pinctrl-0")?)?;
    if pins.property("brcm,pins")? != [0, 0, 0, 40, 0, 0, 0, 41]
        || pins.u32_property("brcm,function")? != 4
    {
        return None;
    }
    if !decode_dma(&fdt, dma_path).contains(&DmaWindow {
        bus_base: 0xc000_0000,
        cpu_base: 0,
        size: 0x4000_0000,
    }) {
        return None;
    }
    let dma = fdt.find_node(dma_path)?;
    let mask = audio_channels(
        dma.u32_property("brcm,dma-channel-mask")?,
        &decode_interrupts(&fdt, dma).ok()?,
    );
    (mask != 0).then_some(mask)
}

/// One MMIO window in the CPU physical address space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegWindow {
    /// First byte of the window.
    pub base: u64,
    /// Window length in bytes.
    pub size: u64,
}

/// GIC interrupt type encoded in the first `interrupts` cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterruptKind {
    /// Shared peripheral interrupt.
    Spi,
    /// Private peripheral interrupt.
    Ppi,
}

/// One interrupt decoded from a GIC `interrupts` specifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GicInterrupt {
    /// SPI or PPI.
    pub kind: InterruptKind,
    /// Number as written in the device tree (the GIC SPI/PPI index, not the INTID).
    pub number: u32,
    /// Trigger type and level flags from the third cell.
    pub trigger: u32,
}

impl GicInterrupt {
    /// Short `spi=126` / `ppi=5` label used in log lines.
    pub fn label(&self) -> String {
        let kind = match self.kind {
            InterruptKind::Spi => "spi",
            InterruptKind::Ppi => "ppi",
        };
        format!("{kind}={}", self.number)
    }

    /// GIC INTID: SPIs start at 32 and PPIs at 16.
    #[must_use]
    pub const fn intid(&self) -> u32 {
        match self.kind {
            InterruptKind::Spi => self.number.saturating_add(32),
            InterruptKind::Ppi => self.number.saturating_add(16),
        }
    }
}

/// One bindable platform device decoded from the device tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSpec {
    /// Absolute node path, for example `/scb/ethernet@7d580000`.
    pub path: String,
    /// Every `compatible` string, in tree order.
    pub compatibles: Vec<String>,
    /// `reg` windows translated to CPU physical addresses.
    pub regs: Vec<RegWindow>,
    /// DMA windows inherited from the nearest ancestor with `dma-ranges`; empty means identity.
    pub dma: Vec<DmaWindow>,
    /// GIC interrupts in tree order.
    pub interrupts: Vec<GicInterrupt>,
    /// The matched GENET node's PHY. Only a GENET driver requires this;
    /// enumeration and other devices are independent of its validity.
    pub genet_phy: Option<Result<raven_genet::dtb::PhyConnection, raven_genet::dtb::DtbError>>,
}

impl DeviceSpec {
    /// The first `compatible` string, which is the most specific one.
    pub fn compatible(&self) -> Option<&str> {
        self.compatibles.first().map(String::as_str)
    }

    /// First `reg` window, or a zero window when the node has none.
    pub fn first_reg(&self) -> Option<RegWindow> {
        self.regs.first().copied()
    }

    /// `spi=157,spi=158` style label, or `none`.
    pub fn irq_label(&self) -> String {
        if self.interrupts.is_empty() {
            return "none".to_string();
        }
        let mut label = String::new();
        for interrupt in &self.interrupts {
            if !label.is_empty() {
                label.push(',');
            }
            label.push_str(&interrupt.label());
        }
        label
    }
}

/// Why a device tree could not produce device specs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DtbError {
    /// The blob is not a valid flattened device tree.
    Fdt(FdtError),
    /// The tree is deeper than the parser's fixed parent scan.
    TooDeep,
    /// A `compatible` property is malformed or empty.
    BadCompatible,
    /// A `reg` property is not a whole number of cells.
    BadReg,
    /// A `reg` address is outside the parent `ranges` windows.
    UnmappedReg,
    /// A node has `interrupts` but no inherited `interrupt-parent`.
    MissingInterruptParent,
    /// The `interrupt-parent` does not name an enabled GIC interrupt controller.
    BadInterruptParent,
    /// The `interrupts` property is truncated or uses an unknown GIC type.
    BadInterrupt,
}

impl core::fmt::Display for DtbError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            DtbError::Fdt(error) => write!(formatter, "device tree: {error}"),
            DtbError::TooDeep => formatter.write_str("device tree is too deep"),
            DtbError::BadCompatible => formatter.write_str("malformed compatible property"),
            DtbError::BadReg => formatter.write_str("malformed reg property"),
            DtbError::UnmappedReg => formatter.write_str("reg is outside the parent ranges"),
            DtbError::MissingInterruptParent => {
                formatter.write_str("interrupts without an interrupt-parent")
            }
            DtbError::BadInterruptParent => {
                formatter.write_str("interrupt-parent is not a GIC interrupt controller")
            }
            DtbError::BadInterrupt => formatter.write_str("malformed GIC interrupts property"),
        }
    }
}

impl From<FdtError> for DtbError {
    fn from(error: FdtError) -> Self {
        DtbError::Fdt(error)
    }
}

/// Decode every enabled node with both a `compatible` and a `reg` property.
///
/// Nodes are returned in depth-first tree order. A node with `status = "disabled"` (or `"fail"`)
/// is skipped together with its subtree, as the device-tree specification requires.
pub fn parse(blob: &[u8]) -> Result<Vec<DeviceSpec>, DtbError> {
    let fdt = Fdt::parse(blob)?;
    let root = fdt.root().ok_or(DtbError::Fdt(FdtError::BadToken))?;
    let mut devices = Vec::new();
    walk(&fdt, root, 0, &mut devices)?;
    Ok(devices)
}

/// Keep the board identifier with the wiring from the same DTB.
#[derive(Default)]
pub struct RadioWiring<'a> {
    /// Primary compatible, never a generic fallback or a guessed model.
    pub board: Option<&'a str>,
    /// Independently checked SDIO and AUX groups.
    pub sources: (bool, bool),
    /// Exclusive AUX resources, present only when both sharing SPI devices are disabled.
    pub aux: Option<AuxWiring>,
}

/// Bluetooth resources from one verified, firmware-applied tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuxWiring {
    /// AUX registers from the shared page base through the UART window.
    pub mmio: RegWindow,
    /// Level interrupt shared by the AUX block.
    pub irq: GicInterrupt,
    /// Verified GPIO specifier for the Bluetooth enable output.
    pub shutdown: ShutdownGpio,
}

/// Check the two independent wiring descriptions in a firmware-applied Pi 4 B
/// tree. These observations confer no grants. The platform owner must still
/// check the real pin mux, clock and source masking before any radio traffic.
pub fn pi4_radio_wiring(blob: &[u8]) -> RadioWiring<'_> {
    let Ok(fdt) = Fdt::parse(blob) else {
        return RadioWiring::default();
    };
    // NetBSD if_bwfm_sdio.c selects board data by compatible index 0.
    let board = fdt.root().and_then(|root| root.property_str("compatible"));
    if board != Some(raven_pi4::radio::PI4_B) {
        return RadioWiring::default();
    }
    let enabled = |path: &str| {
        let node = fdt.find_node(path)?;
        let mut ancestor = Some(node);
        while let Some(n) = ancestor {
            if !matches!(n.property("status"), None | Some(b"ok\0" | b"okay\0")) {
                return None;
            }
            ancestor = n.parent();
        }
        Some(node)
    };
    let host = |path: &str, compatible: &str, base, size, number| {
        let node = enabled(path)?;
        let irq = GicInterrupt {
            kind: InterruptKind::Spi,
            number,
            trigger: 4,
        };
        (node.compatible_with(compatible)
            && decode_regs(node).ok()? == [RegWindow { base, size }]
            && decode_interrupts(&fdt, node).ok()? == [irq])
        .then_some(node)
    };
    let pins = |node: Node<'_>, expected: &[u32], function: &[u32], pulls: Option<&[u32]>| {
        let phandle = node.property("pinctrl-0")?.try_into().ok()?;
        let group = find_phandle(&fdt, u32::from_be_bytes(phandle))?;
        let exact = |name, values: &[u32]| {
            group
                .property(name)
                .is_some_and(|bytes| bytes.len() == values.len() * 4)
                && group
                    .cells(name, 4)
                    .eq(values.iter().copied().map(u64::from))
        };
        Some(
            group.parent()?.compatible_with("brcm,bcm2711-gpio")
                && decode_regs(group.parent()?).ok()?
                    == [RegWindow {
                        base: 0xfe20_0000,
                        size: 0xb4,
                    }]
                && exact("brcm,pins", expected)
                && exact("brcm,function", function)
                && pulls.is_none_or(|values| exact("brcm,pull", values)),
        )
    };
    let Some(expander) =
        enabled("/soc/firmware/gpio").filter(|n| n.compatible_with("raspberrypi,firmware-gpio"))
    else {
        return RadioWiring::default();
    };
    let names = expander.property("gpio-line-names").unwrap_or_default();
    let line_names = || names.split(|&byte| byte == 0);
    let wifi = || {
        // The SDIO probe still observes the existing WLAN enable output;
        // a Bluetooth specifier can never select that output for writes.
        if line_names().nth(1) != Some(b"WL_ON") || !line_names().any(|name| name == b"BT_ON") {
            return None;
        }
        host(
            "/emmc2bus/mmc@7e340000",
            "brcm,bcm2711-emmc2",
            0xfe34_0000,
            256,
            126,
        )?;
        let sdio = host(
            "/soc/mmcnr@7e300000",
            "brcm,bcm2835-sdhci",
            0xfe30_0000,
            256,
            126,
        )?;
        let child = enabled("/soc/mmcnr@7e300000/wifi@1")?;
        let clock = enabled("/soc/cprman@7e101000")?.u32_property("phandle")?;
        Some(
            fdt.find_node("/soc/mmc@7e300000")?.property("status") == Some(b"disabled\0")
                && sdio.property("clocks")?.len() == 8
                && sdio.cells("clocks", 4).eq([u64::from(clock), 28])
                && sdio.property("non-removable") == Some(&[])
                && sdio.u32_property("bus-width") == Some(4)
                && child.compatible_with("brcm,bcm4329-fmac")
                && child.property("reg") == Some(&1u32.to_be_bytes())
                && pins(
                    sdio,
                    &[34, 35, 36, 37, 38, 39],
                    &[7],
                    Some(&[0, 2, 2, 2, 2, 2]),
                )?,
        )
    };
    let bluetooth = || {
        for path in ["/soc/spi@7e215080", "/soc/spi@7e2150c0"] {
            let spi = fdt.find_node(path)?;
            if !spi.compatible_with("brcm,bcm2835-aux-spi")
                || spi.property("status") != Some(b"disabled\0")
            {
                return None;
            }
        }
        let aliases = fdt.find_node("/aliases")?;
        let console = host("/soc/serial@7e201000", "arm,pl011", 0xfe20_1000, 512, 121)?;
        let aux = host(
            "/soc/serial@7e215040",
            "brcm,bcm2835-aux-uart",
            0xfe21_5040,
            64,
            93,
        )?;
        let bt = enabled("/soc/serial@7e215040/bluetooth")?;
        let [controller, offset, flags]: [[u8; 4]; 3] = bt
            .property("shutdown-gpios")?
            .as_chunks::<4>()
            .0
            .try_into()
            .ok()?;
        let shutdown =
            ShutdownGpio::from_cells(u32::from_be_bytes(offset), u32::from_be_bytes(flags))?;
        if !(aliases.property("serial0")==Some(b"/soc/serial@7e201000\0")
            && aliases.property("serial1")==Some(b"/soc/serial@7e215040\0")
            && aliases.property("bluetooth")==Some(b"/soc/serial@7e215040/bluetooth\0")
            && fdt.find_node("/soc/serial@7e201000/bluetooth")?.property("status")==Some(b"disabled\0")
            && bt.compatible_with("brcm,bcm43438-bt")
            && bt.property("shutdown-gpios")?.len()==12
            && expander.property("gpio-controller") == Some(&[])
            && expander.u32_property("#gpio-cells") == Some(2)
            && expander.u32_property("phandle") == Some(u32::from_be_bytes(controller))
            && u32::from_be_bytes(controller) != 0
            && line_names().nth(shutdown.offset() as usize) == Some(b"BT_ON")
            && bt.u32_property("max-speed")==Some(230_400)
            && pins(aux,&[32,33,30,31],&[2], Some(&[0,2,2,0]))?
            // miniuart-bt leaves PL011 pin programming to firmware.
            && (pins(console,&[],&[],None)? || pins(console,&[14,15],&[4],None)?))
        {
            return None;
        }
        let uart = decode_regs(aux).ok()?[0];
        let base = uart.base & !(crate::platform::PLATFORM_PAGE_SIZE as u64 - 1);
        Some(AuxWiring {
            mmio: RegWindow {
                base,
                size: uart.base - base + uart.size,
            },
            irq: decode_interrupts(&fdt, aux).ok()?[0],
            shutdown,
        })
    };
    let aux = bluetooth();
    RadioWiring {
        board,
        sources: (wifi() == Some(true), aux.is_some()),
        aux,
    }
}

/// Add the synthetic `raven,pi4-platform` device that binds `platd`.
///
/// The live Pi 4 firmware tree has separate mailbox and GPIO nodes. `platd` consumes both
/// windows as one multi-BAR device. RNG200 stays with the kernel.
pub fn with_pi4_platform(mut devices: Vec<DeviceSpec>) -> Vec<DeviceSpec> {
    if devices.iter().any(|device| {
        device
            .compatibles
            .iter()
            .any(|value| value == "raven,pi4-platform")
    }) {
        return devices;
    }
    let mailbox = find_reg(&devices, "/soc/mailbox@7e00b880", "brcm,bcm2835-mbox");
    let gpio = find_reg(&devices, "/soc/gpio@7e200000", "brcm,bcm2711-gpio");
    if let (Some(mailbox), Some(gpio)) = (mailbox, gpio) {
        devices.push(DeviceSpec {
            path: String::from("/platd"),
            compatibles: alloc::vec![String::from("raven,pi4-platform")],
            regs: alloc::vec![mailbox, gpio],
            dma: Vec::new(),
            interrupts: Vec::new(),
            genet_phy: None,
        });
    }
    devices
}

fn find_reg(devices: &[DeviceSpec], path: &str, compatible: &str) -> Option<RegWindow> {
    devices
        .iter()
        .find(|device| {
            device.path == path || device.compatibles.iter().any(|value| value == compatible)
        })
        .and_then(DeviceSpec::first_reg)
}

/// Match `drivers.toml` entries to devices by their first equal `compatible` string.
///
/// Entries without `compatible` are PCI entries and are ignored here. The first device in tree
/// order wins when several nodes share a compatible string.
pub fn match_drivers<'a>(
    devices: &'a [DeviceSpec],
    drivers: &'a [raven_proto_dev::DriverSpec],
) -> Vec<(&'a DeviceSpec, &'a raven_proto_dev::DriverSpec)> {
    let mut matched = Vec::new();
    for driver in drivers {
        let Some(compatible) = driver.compatible.as_deref() else {
            continue;
        };
        if let Some(device) = devices
            .iter()
            .find(|device| device.compatibles.iter().any(|value| value == compatible))
        {
            matched.push((device, driver));
        }
    }
    matched
}

fn walk(
    fdt: &Fdt<'_>,
    node: Node<'_>,
    depth: usize,
    devices: &mut Vec<DeviceSpec>,
) -> Result<(), DtbError> {
    if depth > MAX_DEPTH {
        return Err(DtbError::TooDeep);
    }
    if !is_enabled(&node) {
        return Ok(());
    }
    if node.property("compatible").is_some() && node.property("reg").is_some() && mmio_child(&node)
    {
        devices.push(decode_device(fdt, node, depth)?);
    }
    for child in node.children() {
        walk(fdt, child, depth.saturating_add(1), devices)?;
    }
    Ok(())
}

/// Whether `node` sits on a bus whose addresses translate to the CPU physical space.
///
/// A non-root bus without `ranges` has a private address space (SPI chip selects, NVMEM cell
/// offsets); its children are not platform MMIO devices. A bus with `ranges` still reports an
/// `UnmappedReg` error when an address falls outside the declared windows.
fn mmio_child(node: &Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return true;
    };
    parent.parent().is_none() || parent.property("ranges").is_some()
}

fn is_enabled(node: &Node<'_>) -> bool {
    !matches!(
        node.property_str("status"),
        Some("disabled" | "fail" | "fail-sss")
    )
}

fn decode_device(fdt: &Fdt<'_>, node: Node<'_>, depth: usize) -> Result<DeviceSpec, DtbError> {
    let path = node_path(node, depth)?;
    let compatibles = decode_compatibles(node)?;
    let regs = decode_regs(node)?;
    let dma = decode_dma(fdt, &path);
    let interrupts = decode_interrupts(fdt, node)?;
    let genet_phy = raven_genet::dtb::GENET_COMPATIBLES
        .iter()
        .any(|name| node.compatible_with(name))
        .then(|| {
            let mac = regs.first().ok_or(raven_genet::dtb::DtbError::BadReg)?;
            raven_genet::dtb::phy_connection(node, mac.size)
        });
    Ok(DeviceSpec {
        genet_phy,
        path,
        compatibles,
        regs,
        dma,
        interrupts,
    })
}

fn node_path(node: Node<'_>, depth: usize) -> Result<String, DtbError> {
    let mut components = Vec::new();
    let mut current = Some(node);
    let mut levels = depth;
    while let Some(node) = current {
        if levels > MAX_DEPTH {
            return Err(DtbError::TooDeep);
        }
        let name = node.name();
        if !name.is_empty() {
            components.push(name);
        }
        current = node.parent();
        levels = levels.saturating_add(1);
    }
    let mut path = String::new();
    for component in components.iter().rev() {
        path.push('/');
        path.push_str(component);
    }
    if path.is_empty() {
        path.push('/');
    }
    Ok(path)
}

fn decode_compatibles(node: Node<'_>) -> Result<Vec<String>, DtbError> {
    let value = node.property("compatible").ok_or(DtbError::BadCompatible)?;
    let mut compatibles = Vec::new();
    for entry in value.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let text = core::str::from_utf8(entry).map_err(|_| DtbError::BadCompatible)?;
        compatibles.push(text.to_string());
    }
    if compatibles.is_empty() {
        return Err(DtbError::BadCompatible);
    }
    Ok(compatibles)
}

fn decode_regs(node: Node<'_>) -> Result<Vec<RegWindow>, DtbError> {
    let parent = node.parent().ok_or(DtbError::BadReg)?;
    let address_cells = parent.address_cells();
    let size_cells = parent.size_cells();
    if address_cells > 2 || size_cells > 2 {
        return Err(DtbError::BadReg);
    }
    let mut regs = Vec::new();
    for (address, size) in node
        .reg_checked(address_cells, size_cells)
        .map_err(|_| DtbError::BadReg)?
    {
        let base =
            raven_fdt_lite::translate_address(&node, address).ok_or(DtbError::UnmappedReg)?;
        regs.push(RegWindow { base, size });
    }
    if regs.is_empty() {
        return Err(DtbError::BadReg);
    }
    Ok(regs)
}

fn decode_dma(fdt: &Fdt<'_>, path: &str) -> Vec<DmaWindow> {
    let mut windows = [DmaWindow::EMPTY; 8];
    let Some(count) = fdt.dma_windows_for(path, &mut windows) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for window in windows.iter().take(count) {
        result.push(*window);
    }
    result
}

fn decode_interrupts(fdt: &Fdt<'_>, node: Node<'_>) -> Result<Vec<GicInterrupt>, DtbError> {
    let Some(value) = node.property("interrupts") else {
        return Ok(Vec::new());
    };
    if value.is_empty() || !value.len().is_multiple_of(12) {
        return Err(DtbError::BadInterrupt);
    }
    let phandle = interrupt_parent(node).ok_or(DtbError::MissingInterruptParent)?;
    let controller = find_phandle(fdt, phandle).ok_or(DtbError::BadInterruptParent)?;
    if !is_gic(&controller)
        || controller.u32_property("#interrupt-cells") != Some(3)
        || controller.property("interrupt-controller").is_none()
    {
        return Err(DtbError::BadInterruptParent);
    }
    let mut cells = node.cells("interrupts", 4);
    let mut interrupts = Vec::new();
    while let Some(kind) = cells.next() {
        let number = cells.next().ok_or(DtbError::BadInterrupt)?;
        let trigger = cells.next().ok_or(DtbError::BadInterrupt)?;
        let kind = match kind {
            0 => InterruptKind::Spi,
            1 => InterruptKind::Ppi,
            _ => return Err(DtbError::BadInterrupt),
        };
        let number = u32::try_from(number).map_err(|_| DtbError::BadInterrupt)?;
        let trigger = u32::try_from(trigger).map_err(|_| DtbError::BadInterrupt)?;
        interrupts.push(GicInterrupt {
            kind,
            number,
            trigger,
        });
    }
    Ok(interrupts)
}

fn interrupt_parent(node: Node<'_>) -> Option<u32> {
    let mut current = Some(node);
    while let Some(node) = current {
        if let Some(value) = node.property("interrupt-parent") {
            let bytes: [u8; 4] = value.try_into().ok()?;
            return Some(u32::from_be_bytes(bytes));
        }
        current = node.parent();
    }
    None
}

fn find_phandle<'a>(fdt: &Fdt<'a>, phandle: u32) -> Option<Node<'a>> {
    let root = fdt.root()?;
    find_phandle_in(root, phandle, 0)
}

fn find_phandle_in<'a>(node: Node<'a>, phandle: u32, depth: usize) -> Option<Node<'a>> {
    if depth > MAX_DEPTH {
        return None;
    }
    for property in ["phandle", "linux,phandle"] {
        let Some(value) = node.property(property) else {
            continue;
        };
        let bytes: [u8; 4] = value.try_into().ok()?;
        if u32::from_be_bytes(bytes) == phandle {
            return Some(node);
        }
    }
    for child in node.children() {
        if let Some(found) = find_phandle_in(child, phandle, depth.saturating_add(1)) {
            return Some(found);
        }
    }
    None
}

fn is_gic(node: &Node<'_>) -> bool {
    ["arm,gic-400", "arm,cortex-a15-gic", "arm,gic-v3"]
        .iter()
        .any(|name| node.compatible_with(name))
}
