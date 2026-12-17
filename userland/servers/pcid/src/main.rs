// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `pcid`: PCI configuration-space enumerator and the `pci:` scheme.
//!
//! The server holds the root-device grant. It maps the ACPI blob, finds the MCFG/ECAM window,
//! enumerates the first PCI bus, and exposes one file per function plus `info`, `bars`, `config`,
//! `barN`, `dma` and `irq` endpoints. Opening a BAR, configuration page, DMA buffer or IRQ
//! endpoint attaches a fresh handle to the client.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod pi4;

#[cfg(target_os = "none")]
mod program {
    use alloc::collections::BTreeMap;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use crate::pi4;
    use raven_abi::errno::Errno;
    use raven_abi::types::Handle;
    use raven_proto_dev::{DEVICE_INFO_LEN, DeviceInfo};
    use raven_proto_fs::{DT_REG, DirEntry, DirEntryHeader, S_IFREG, Stat};
    use raven_rt::entry;
    use raven_scheme::{Ctx, Handler, HandlerResult, Kernel, Opened, RtKernel, Server};

    entry!(main);

    const PAGE: usize = 4096;
    const ACPI_BLOB: u32 = 1;
    const BLOB_MAGIC: u32 = 0x3143_4152;
    const BLOB_HEADER: usize = 24;
    const BLOB_ENTRY: usize = 20;
    const ECAM_BUS_BYTES: usize = 1 << 20;
    const ECAM_DEVICE_STRIDE: usize = 0x8000;
    const OPEN_OPCODE: u16 = 1;
    const OPEN_READ: u32 = 1;
    /// DMA buffer `pcid` hands a driver: two virtqueues plus a frame pool (B13c).
    const DRIVER_DMA_LEN: usize = 64 * 1024;
    /// VL805 on the Pi 4 needs 31 scratchpad pages plus controller structures (156 KiB).
    /// Keep a bounded 256 KiB grant without changing the existing ACPI allocation policy.
    const PI4_DRIVER_DMA_LEN: usize = 256 * 1024;
    /// ACPI/ECAM PCI functions address 32-bit bus addresses.
    const DRIVER_DMA_MASK_BITS: u32 = 32;
    /// The live Pi 4 firmware may move the PCIe inbound window above 4 GiB, so
    /// the VL805 xHCI function needs 64-bit DMA addresses (Linux xhci-pci does not disable
    /// 64-bit support for it).
    const PI4_DMA_MASK_BITS: u32 = 64;
    /// PCI spec value for "interrupt line unknown / not connected".
    const IRQ_LINE_NONE: u8 = 0xFF;

    /// The real kernel, plus `pcid`'s ownership rule for Open attachments.
    ///
    /// `Opened::Attach` hands a staging handle to the client: the reply installs a client-side
    /// derivative of the same object, so the server's copy must be closed or the object (and its
    /// GSI claim, for an IRQ) lives for the lifetime of `pcid`. Closing after the send also covers
    /// the failed-send case, where the client received nothing.
    #[derive(Clone, Copy, Debug, Default)]
    struct AttachKernel {
        inner: RtKernel,
    }

    impl Kernel for AttachKernel {
        fn scheme_register(&self, name: &str) -> Result<(), Errno> {
            self.inner.scheme_register(name)
        }

        fn recv(&self, packet: &mut [u8]) -> Result<Handle, Errno> {
            self.inner.recv(packet)
        }

        fn recv_timeout(
            &self,
            packet: &mut [u8],
            timeout_ms: u64,
        ) -> Result<Option<Handle>, Errno> {
            self.inner.recv_timeout(packet, timeout_ms)
        }

        fn send(&self, request: Handle, packet: &[u8]) -> Result<(), Errno> {
            self.inner.send(request, packet)
        }

        fn send_attach(
            &self,
            request: Handle,
            packet: &[u8],
            attachments: &[raven_scheme::Attachment],
        ) -> Result<(), Errno> {
            let result = self.inner.send_attach(request, packet, attachments);
            for attachment in attachments {
                let _ = raven_rt::handle_close(Handle(attachment.handle));
            }
            result
        }
    }

    struct OpenFile {
        data: Vec<u8>,
        cursor: usize,
    }

    struct PcidHandler {
        root: Handle,
        devices: Vec<DeviceInfo>,
        /// Probed BAR sizes, parallel to `devices` (0 = absent or I/O BAR).
        sizes: Vec<[u64; 6]>,
        /// Snapshot of each function's 4 KiB config page (Pi 4 indirect config path).
        configs: Vec<Vec<u8>>,
        /// Physical ECAM base, used to attach one function's configuration page.
        ecam_base: u64,
        /// Present when the Pi 4 BCM2711 path supplied the devices.
        pi4: Option<pi4::Pi4Info>,
        /// Flags used for DMA buffers handed to drivers.
        dma_flags: u32,
        /// Bus-address mask width used for DMA buffers on this platform.
        dma_mask_bits: u32,
        /// Resource allocation size for the `/dma` endpoint (not the config snapshot).
        dma_len: usize,
        files: BTreeMap<u64, OpenFile>,
        pending: Option<(u64, String)>,
    }

    fn main(_args: raven_rt::Args) -> i32 {
        let root = Handle::ROOT_DEVICE;
        if let Some(dtb) = map_live_dtb(root) {
            if let Some(info) = pi4::discover(dtb) {
                pi4::trace(|| {
                    alloc::format!(
                        "pcid: pi4 discovered base={:#x} outbound={:#x}->{:#x} size={:#x}",
                        info.controller_base,
                        info.outbound_pci_base,
                        info.outbound_cpu_base,
                        info.outbound_size
                    )
                });
                return run_pi4(root, info);
            }
            raven_rt::console_eprintln!("pcie: BCM2711 controller absent");
        }
        run_acpi(root)
    }

    fn run_pi4(root: Handle, info: pi4::Pi4Info) -> i32 {
        let (devices, sizes, configs) = match pi4::bring_up(root, &info) {
            Ok(found) => (found.devices, found.sizes, found.configs),
            Err(error) => {
                raven_rt::console_eprintln!("pcie: initialization failed: {error}");
                (Vec::new(), Vec::new(), Vec::new())
            }
        };
        pi4::trace(|| alloc::format!("pcid: devices={}", devices.len()));
        if !devices.is_empty() {
            raven_rt::console_println!("pcie: VL805 firmware ready");
        }
        let mut server = match Server::register_with(AttachKernel::default(), "pci") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("pcie: PCI service failed: {}", error.description());
                return 1;
            }
        };
        pi4::trace(|| "pcid: pci scheme ready".to_string());
        let mut handler = PcidHandler {
            root,
            devices,
            sizes,
            configs,
            ecam_base: 0,
            pi4: Some(info),
            dma_flags: raven_rt::DMA_FLAG_NON_CACHEABLE,
            dma_mask_bits: PI4_DMA_MASK_BITS,
            dma_len: PI4_DRIVER_DMA_LEN,
            files: BTreeMap::new(),
            pending: None,
        };
        serve_server(&mut server, &mut handler)
    }

    fn run_acpi(root: Handle) -> i32 {
        let acpi = match raven_rt::boot_blob(root, ACPI_BLOB) {
            Ok(handle) => handle,
            Err(error) => {
                raven_rt::console_eprintln!("pcid: acpi blob: {}", error.description());
                return 1;
            }
        };
        let acpi_map = match map_acpi(acpi) {
            Ok(blob) => blob,
            Err(error) => {
                raven_rt::console_eprintln!("pcid: acpi map: {}", error.description());
                return 1;
            }
        };
        let (ecam_base, bus) = match mcfg(acpi_map) {
            Some(value) => value,
            None => {
                raven_rt::console_eprintln!("pcid: MCFG missing");
                return 1;
            }
        };
        let ecam_handle = match raven_rt::mmio_create(root, ecam_base, ECAM_BUS_BYTES, 0) {
            Ok(handle) => handle,
            Err(error) => {
                raven_rt::console_eprintln!("pcid: ecam mmio: {}", error.description());
                return 1;
            }
        };
        // One writable mapping serves both directions: BAR sizing writes the BAR registers (all
        // ones, then the original value) and the enumeration only reads. The values are restored
        // before the server starts.
        let ecam_write = match raven_rt::map_mmio_mut(ecam_handle, ECAM_BUS_BYTES) {
            Ok(ecam) => ecam,
            Err(error) => {
                raven_rt::console_eprintln!("pcid: ecam rw map: {}", error.description());
                return 1;
            }
        };
        let (devices, sizes) = enumerate_and_size(ecam_write, bus);
        for device in &devices {
            raven_rt::console_println!(
                "pcid: device {} vendor={:#06x} device={:#06x} class={:#04x} subclass={:#04x} irq_line={} irq_pin={}",
                device.name(),
                device.vendor,
                device.device,
                device.class,
                device.subclass,
                device.interrupt_line,
                device.interrupt_pin
            );
        }
        raven_rt::console_println!("pcid: devices={}", devices.len());
        let mut server = match Server::register_with(AttachKernel::default(), "pci") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("pcid: pci: {}", error.description());
                return 1;
            }
        };
        let mut handler = PcidHandler {
            root,
            devices,
            sizes,
            configs: Vec::new(),
            ecam_base,
            pi4: None,
            dma_flags: 0,
            dma_mask_bits: DRIVER_DMA_MASK_BITS,
            dma_len: DRIVER_DMA_LEN,
            files: BTreeMap::new(),
            pending: None,
        };
        serve_server(&mut server, &mut handler)
    }

    fn serve_server(server: &mut Server<AttachKernel>, handler: &mut PcidHandler) -> i32 {
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            if packet.packet.opcode == OPEN_OPCODE
                && let Ok(path) = core::str::from_utf8(packet.packet.path_bytes())
            {
                if handler.pi4.is_some() {
                    pi4::trace(|| {
                        alloc::format!("pcid: open path={path:?} flags={:#x}", packet.packet.flags)
                    });
                }
                handler.pending = Some((packet.packet.file_id, path.to_string()));
            }
            if let Err(error) = server.dispatch(packet, handler)
                && handler.pi4.is_some()
            {
                raven_rt::console_eprintln!("pcid: dispatch error {}", error.description());
            }
        }
    }

    /// Map the live firmware DTB through the root device's `BOOT_BLOB` kind 2.
    fn map_live_dtb(root: Handle) -> Option<&'static [u8]> {
        const DTB_BLOB: u32 = 2;
        let blob = raven_rt::boot_blob(root, DTB_BLOB).ok()?;
        let first = raven_rt::map_mmio(blob, PAGE).ok()?;
        let totalsize = u32::from_be_bytes(first.get(4..8)?.try_into().ok()?) as usize;
        if !(40..=4 * 1024 * 1024).contains(&totalsize) {
            return None;
        }
        let length = totalsize.checked_add(PAGE - 1)? & !(PAGE - 1);
        raven_rt::map_mmio(blob, length).ok()
    }

    /// Map the complete ACPI bundle. The kernel captures at most 256 KiB and rounds the memory
    /// object up to pages; the exact size is not exposed, so probe downward from the maximum.
    fn map_acpi(handle: Handle) -> Result<&'static [u8], Errno> {
        let mut len = 256 * 1024;
        loop {
            match raven_rt::map_mmio(handle, len) {
                Ok(blob) => return Ok(blob),
                Err(Errno::EINVAL) if len > PAGE => len /= 2,
                Err(error) => return Err(error),
            }
        }
    }

    fn mcfg(blob: &[u8]) -> Option<(u64, u8)> {
        if read_u32(blob, 0)? != BLOB_MAGIC {
            return None;
        }
        let count = read_u32(blob, 16)? as usize;
        let mut index = 0usize;
        while index < count {
            let entry = BLOB_HEADER.checked_add(index.checked_mul(BLOB_ENTRY)?)?;
            if read_u32(blob, entry)? == u32::from_le_bytes(*b"MCFG") {
                let offset = read_u32(blob, entry.checked_add(8)?)? as usize;
                let length = read_u32(blob, entry.checked_add(12)?)? as usize;
                if offset == 0 || length < 56 {
                    return None;
                }
                let end = offset.checked_add(length)?;
                let mcfg = blob.get(offset..end)?;
                let base = read_u64(mcfg, 44)?;
                let segment = read_u16(mcfg, 52)?;
                let start = read_u8(mcfg, 54)?;
                let last = read_u8(mcfg, 55)?;
                if segment != 0 || base == 0 || start > last {
                    return None;
                }
                return Some((base, start));
            }
            index = index.checked_add(1)?;
        }
        None
    }

    fn enumerate(ecam: &[u8], bus: u8) -> Vec<DeviceInfo> {
        let mut devices = Vec::new();
        let mut slot = 0usize;
        while slot < 32 {
            let mut function = 0usize;
            while function < 8 {
                let offset = usize::from(bus)
                    .saturating_mul(ECAM_BUS_BYTES)
                    .saturating_add(slot.saturating_mul(ECAM_DEVICE_STRIDE))
                    .saturating_add(function.saturating_mul(PAGE));
                let Some(config) = ecam.get(offset..) else {
                    return devices;
                };
                let vendor = read_u16(config, 0).unwrap_or(0xFFFF);
                if vendor == 0xFFFF {
                    if function == 0 {
                        break;
                    }
                    function = function.saturating_add(1);
                    continue;
                }
                let mut bars = [0u32; 6];
                let mut bar = 0usize;
                while bar < 6 {
                    bars[bar] = read_u32(config, 0x10 + bar * 4).unwrap_or(0);
                    bar = bar.saturating_add(1);
                }
                devices.push(DeviceInfo {
                    bus,
                    slot: slot as u8,
                    function: function as u8,
                    class: read_u8(config, 0x0b).unwrap_or(0),
                    subclass: read_u8(config, 0x0a).unwrap_or(0),
                    prog_if: read_u8(config, 0x09).unwrap_or(0),
                    revision: read_u8(config, 0x08).unwrap_or(0),
                    vendor,
                    device: read_u16(config, 2).unwrap_or(0),
                    bars,
                    interrupt_line: read_u8(config, 0x3c).unwrap_or(0),
                    interrupt_pin: read_u8(config, 0x3d).unwrap_or(0),
                });
                function = function.saturating_add(1);
            }
            slot = slot.saturating_add(1);
        }
        devices
    }

    /// Size the BARs of every enumerated function, then hand both lists back.
    fn enumerate_and_size(ecam: &mut [u8], bus: u8) -> (Vec<DeviceInfo>, Vec<[u64; 6]>) {
        let devices = enumerate(ecam, bus);
        let sizes = probe_sizes(ecam, &devices);
        (devices, sizes)
    }

    /// Offset of one function's 4 KiB configuration page inside the ECAM bus window.
    fn ecam_offset(bus: u8, slot: u8, function: u8) -> usize {
        usize::from(bus)
            .saturating_mul(ECAM_BUS_BYTES)
            .saturating_add(usize::from(slot).saturating_mul(ECAM_DEVICE_STRIDE))
            .saturating_add(usize::from(function).saturating_mul(PAGE))
    }

    /// Probe each memory BAR's size by writing all ones and reading the mask back.
    ///
    /// The original value is restored immediately. I/O and absent BARs report zero; a 64-bit BAR
    /// consumes two slots and the second one stays zero.
    fn probe_sizes(ecam: &mut [u8], devices: &[DeviceInfo]) -> Vec<[u64; 6]> {
        const MAX_BAR_BYTES: u64 = 256 * 1024 * 1024;
        let mut sizes = Vec::with_capacity(devices.len());
        for device in devices {
            let offset = ecam_offset(device.bus, device.slot, device.function);
            let mut entry = [0u64; 6];
            let mut index = 0usize;
            while index < 6 {
                let Some(config) = ecam.get_mut(offset..) else {
                    break;
                };
                let register = 0x10 + index * 4;
                let value = read_u32(config, register).unwrap_or(0xFFFF_FFFF);
                if value == 0 || value & 1 != 0 {
                    index += 1;
                    continue;
                }
                let wide = (value >> 1) & 0x3 == 2 && index < 5;
                let saved_high = if wide {
                    read_u32(config, register + 4).unwrap_or(0)
                } else {
                    0
                };
                let _ = write_u32(config, register, 0xFFFF_FFFF);
                if wide {
                    let _ = write_u32(config, register + 4, 0xFFFF_FFFF);
                }
                let mask_low = read_u32(config, register).unwrap_or(0) & !0xF;
                let mask_high = if wide {
                    read_u32(config, register + 4).unwrap_or(0)
                } else {
                    0
                };
                let _ = write_u32(config, register, value);
                if wide {
                    let _ = write_u32(config, register + 4, saved_high);
                }
                let mask = if wide {
                    u64::from(mask_low) | (u64::from(mask_high) << 32)
                } else {
                    u64::from(mask_low)
                };
                if mask != 0 {
                    // The size is the lowest set bit of the mask: devices only decode the address
                    // bits they implement, so the high bits of the all-ones write read back as
                    // zero and `!mask + 1` would be nonsense.
                    let size = mask & mask.wrapping_neg();
                    if size <= MAX_BAR_BYTES {
                        entry[index] = size;
                    }
                }
                index += if wide { 2 } else { 1 };
            }
            sizes.push(entry);
        }
        sizes
    }

    /// One line per BAR for the `bars` endpoint: `index kind size`.
    fn bars_text(device: &DeviceInfo, sizes: &[u64; 6]) -> String {
        let mut text = String::new();
        for index in 0..6 {
            let value = device.bars.get(index).copied().unwrap_or(0);
            let kind = if value == 0 {
                "absent"
            } else if value & 1 != 0 {
                "io"
            } else {
                "memory"
            };
            let size = sizes.get(index).copied().unwrap_or(0);
            text.push_str(&alloc::format!("{index} {kind} {size}\n"));
        }
        text
    }

    impl Handler for PcidHandler {
        fn open(
            &mut self,
            path: &str,
            flags: u32,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            if self.pi4.is_some() {
                pi4::trace(|| {
                    alloc::format!(
                        "pcid: handler open path={path:?} flags={flags:#x} pending={}",
                        self.pending.is_some()
                    )
                });
            }
            let Some((file_id, expected)) = self.pending.take() else {
                return Err(Errno::EINVAL.into());
            };
            if expected != path || flags & OPEN_READ == 0 {
                if self.pi4.is_some() {
                    pi4::trace(|| {
                        alloc::format!(
                            "pcid: open rejected expected={expected:?} path={path:?} flags={flags:#x}"
                        )
                    });
                }
                return Err(Errno::EINVAL.into());
            }
            if path.is_empty() || path == "/" {
                let data = self.directory();
                if self.pi4.is_some() {
                    pi4::trace(|| {
                        alloc::format!(
                            "pcid: root directory served file={file_id} bytes={}",
                            data.len()
                        )
                    });
                }
                self.files.insert(file_id, OpenFile { data, cursor: 0 });
                return Ok(Opened::File(file_id));
            }
            let rest = path.strip_prefix('/').ok_or(Errno::EINVAL)?;
            let (name, endpoint) = rest.split_once('/').unwrap_or((rest, ""));
            let device = self
                .devices
                .iter()
                .find(|device| device.name() == name)
                .copied()
                .ok_or(Errno::ENOENT)?;
            if endpoint == "info" {
                let mut bytes = [0u8; DEVICE_INFO_LEN];
                device.encode(&mut bytes);
                self.files.insert(
                    file_id,
                    OpenFile {
                        data: bytes.to_vec(),
                        cursor: 0,
                    },
                );
                return Ok(Opened::File(file_id));
            }
            if endpoint == "bars" {
                let position = self
                    .devices
                    .iter()
                    .position(|candidate| candidate.name() == name)
                    .ok_or(Errno::ENOENT)?;
                let sizes = self.sizes.get(position).copied().unwrap_or([0u64; 6]);
                let data = bars_text(&device, &sizes).into_bytes();
                self.files.insert(file_id, OpenFile { data, cursor: 0 });
                return Ok(Opened::File(file_id));
            }
            if endpoint == "config" {
                if self.pi4.is_some() {
                    // The Pi 4 has indirect config registers, not an ECAM window: hand the driver
                    // a read-only DMA page containing the config snapshot taken during bring-up.
                    let position = self
                        .devices
                        .iter()
                        .position(|candidate| candidate.name() == name)
                        .ok_or(Errno::ENOENT)?;
                    let handle = match raven_rt::dma_alloc(
                        self.root,
                        PAGE,
                        PAGE,
                        self.dma_mask_bits,
                        self.dma_flags,
                    ) {
                        Ok(handle) => handle,
                        Err(error) => {
                            raven_rt::console_eprintln!(
                                "pcid: config dma_alloc failed: {}",
                                error.description()
                            );
                            return Err(error.into());
                        }
                    };
                    let window = match raven_rt::map_mmio_mut(handle, PAGE) {
                        Ok(window) => window,
                        Err(error) => {
                            raven_rt::console_eprintln!(
                                "pcid: config dma map failed: {}",
                                error.description()
                            );
                            return Err(error.into());
                        }
                    };
                    window.fill(0);
                    if let Some(snapshot) = self.configs.get(position) {
                        let length = snapshot.len().min(window.len());
                        window[..length].copy_from_slice(&snapshot[..length]);
                    }
                    let region = raven_driver::DmaRegion::new(window, 0);
                    region.publish();
                    pi4::trace(|| {
                        alloc::format!(
                            "pcid: config mapped id={:#010x}",
                            region.read_u32(0).unwrap_or(0)
                        )
                    });
                    return Ok(Opened::Attach(handle));
                }
                // One function's 4 KiB configuration page, attached read-only; the client maps it
                // with `map_mmio` and walks the capability list through `raven-driver`.
                let phys = self.ecam_base.saturating_add(ecam_offset(
                    device.bus,
                    device.slot,
                    device.function,
                ) as u64);
                let handle = raven_rt::mmio_create(self.root, phys, PAGE, 0)?;
                return Ok(Opened::Attach(handle));
            }
            if endpoint == "dma" {
                // A fresh bounded DMA buffer for this function, created with the RootDevice
                // capability `pcid` holds and attached to the client. On the Pi 4 path the
                // buffer is non-cacheable so the controller and CPU see the xHCI rings without
                // per-transfer maintenance.
                let handle = raven_rt::dma_alloc(
                    self.root,
                    self.dma_len,
                    PAGE,
                    self.dma_mask_bits,
                    self.dma_flags,
                )?;
                return Ok(Opened::Attach(handle));
            }
            if endpoint == "irq" {
                // The function's legacy INTx line, as reported by the configuration header. MSI
                // and MSI-X need per-vector programming and are a later ticket.
                if device.interrupt_line == IRQ_LINE_NONE {
                    return Err(Errno::ENOENT.into());
                }
                let handle = raven_rt::irq_create(
                    self.root,
                    raven_rt::IRQ_LEGACY,
                    u32::from(device.interrupt_line),
                    None,
                )?;
                return Ok(Opened::Attach(handle));
            }
            if let Some(index) = endpoint.strip_prefix("bar") {
                let index: usize = index.parse().map_err(|_| Errno::EINVAL)?;
                let position = self
                    .devices
                    .iter()
                    .position(|candidate| candidate.name() == name)
                    .ok_or(Errno::ENOENT)?;
                let size = self
                    .sizes
                    .get(position)
                    .and_then(|sizes| sizes.get(index))
                    .copied()
                    .unwrap_or(0);
                if size == 0 {
                    return Err(Errno::ENOENT.into());
                }
                // A PCI BAR can be smaller than the platform page while the kernel
                // MMIO contract maps whole pages. Round the length up so a 256-byte
                // sdhci-pci BAR0 still gets a page-aligned handle.
                let page = PAGE as u64;
                let size = (size.checked_add(page - 1).ok_or(Errno::EINVAL)?) & !(page - 1);
                let raw = bar_phys(device.bars, index).ok_or(Errno::ENOENT)?;
                let phys = match self.pi4 {
                    Some(info) => pi4::translate_bar(&info, raw).ok_or(Errno::ENOENT)?,
                    None => raw,
                };
                let handle = raven_rt::mmio_create(
                    self.root,
                    phys,
                    usize::try_from(size).map_err(|_| Errno::EINVAL)?,
                    0,
                )?;
                return Ok(Opened::Attach(handle));
            }
            Err(Errno::ENOENT.into())
        }

        fn read(&mut self, file: u64, _offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            let cursor = self.files.get(&file).ok_or(Errno::EBADF)?.cursor;
            let remaining = self
                .files
                .get(&file)
                .ok_or(Errno::EBADF)?
                .data
                .get(cursor..)
                .unwrap_or(&[]);
            let length = remaining.len().min(buffer.len());
            let target = buffer.get_mut(..length).ok_or(Errno::EINVAL)?;
            target.copy_from_slice(remaining.get(..length).ok_or(Errno::EINVAL)?);
            if let Some(open) = self.files.get_mut(&file) {
                open.cursor = open.cursor.saturating_add(length);
            }
            Ok(length)
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            self.files
                .remove(&file)
                .map(|_| ())
                .ok_or_else(|| Errno::EBADF.into())
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            let data = &self.files.get(&file).ok_or(Errno::EBADF)?.data;
            let size = data.len() as u64;
            Ok(Stat {
                ino: file.wrapping_add(1),
                size,
                blocks: size.div_ceil(512),
                mode: S_IFREG | 0o444,
                nlink: 1,
                ..Stat::default()
            })
        }
    }

    impl PcidHandler {
        fn directory(&self) -> Vec<u8> {
            let mut data = Vec::new();
            for (index, device) in self.devices.iter().enumerate() {
                let name = device.name();
                let entry = DirEntry {
                    header: DirEntryHeader {
                        ino: index as u64 + 1,
                        kind: DT_REG,
                        name_len: u8::try_from(name.len()).unwrap_or(0),
                        pad: [0; 6],
                    },
                    name: name.as_bytes(),
                };
                let length = entry.encoded_len();
                let start = data.len();
                data.resize(start + length, 0);
                let _ = entry.encode(&mut data[start..]);
            }
            data
        }
    }

    fn bar_phys(bars: [u32; 6], index: usize) -> Option<u64> {
        let value = *bars.get(index)?;
        if value == 0 || value & 1 != 0 {
            return None;
        }
        match (value >> 1) & 0x3 {
            0 => Some(u64::from(value & !0xF)),
            2 => {
                let high = *bars.get(index.checked_add(1)?)?;
                Some(u64::from(value & !0xF) | (u64::from(high) << 32))
            }
            _ => None,
        }
    }

    fn read_u8(bytes: &[u8], offset: usize) -> Option<u8> {
        bytes.get(offset).copied()
    }

    fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
        Some(u16::from_le_bytes(
            bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?,
        ))
    }

    fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
        ))
    }

    fn write_u32(bytes: &mut [u8], offset: usize, value: u32) -> Option<()> {
        let end = offset.checked_add(4)?;
        bytes
            .get_mut(offset..end)?
            .copy_from_slice(&value.to_le_bytes());
        Some(())
    }

    fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
        Some(u64::from_le_bytes(
            bytes.get(offset..offset.checked_add(8)?)?.try_into().ok()?,
        ))
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
