// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The real BAR/DMA/IRQ path for the Pi 4 xHCI function.
//!
//! The driver maps BAR0, the function configuration page, a DMA buffer and the legacy IRQ, then
//! drives the standard xHCI controller through `raven-xhci`. The Pi 4 VL805 BAR/IRQ routing and
//! every real enumeration result remain UNVERIFIED; the `pi4-usb` qtest uses the D1 model path.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;

use raven_abi::types::Handle;
use raven_driver::{ConfigRegion, DmaRegion, Irq, MmioRegion};
use raven_usb_core::descriptor::{Direction as EndpointDirection, TransferType};
use raven_usb_core::{
    AddressPool, ControlError, ControlTransport, Enumerator, SetupPacket, UsbError,
};
use raven_usb_hid::parse_hid_descriptor;
use raven_xhci::{ControlDirection, Controller, EP1_DCI, MIN_DMA_LEN, Seam, TrbType, XhciError};
use usb_hid::{Error as HidError, KeyboardService, SetupPacket as HidSetup, TransferRing};

const BAR_HANDLE: Handle = Handle::new(3, 0);
const CONFIG_HANDLE: Handle = Handle::new(4, 0);
const DMA_HANDLE: Handle = Handle::new(5, 0);
const IRQ_HANDLE: Handle = Handle::new(6, 0);

fn log_line(arguments: core::fmt::Arguments<'_>) {
    let text = format!("{}", arguments);
    let _ = raven_rt::debug_write(text.as_bytes());
    let _ = raven_rt::debug_write(b"\n");
}

macro_rules! xlog {
    ($($arg:tt)*) => {{
        log_line(format_args!($($arg)*));
    }};
}

pub fn run(args: raven_rt::Args) -> Result<(), String> {
    xlog!("pi4-xhci: driver starting");
    let (bar_size, dma_size) = parse_args(args)?;
    if bar_size == 0 || dma_size < MIN_DMA_LEN {
        return Err("devd passed no usable BAR/DMA buffer".to_string());
    }

    let bar_window = raven_rt::map_mmio_mut(BAR_HANDLE, bar_size)
        .map_err(|error| format!("BAR map: {}", error.description()))?;
    let config_window = raven_rt::map_mmio(CONFIG_HANDLE, raven_driver::PAGE)
        .map_err(|error| format!("config map: {}", error.description()))?;
    let config = ConfigRegion::new(config_window);
    let vendor = config
        .read_u16(0)
        .map_err(|_| "config vendor".to_string())?;
    let device = config
        .read_u16(2)
        .map_err(|_| "config device".to_string())?;
    if vendor != 0x1106 || device != 0x3483 {
        return Err(format!(
            "invalid VL805 config snapshot {vendor:04x}:{device:04x}"
        ));
    }
    let dma_info = raven_rt::dma_info(DMA_HANDLE)
        .map_err(|error| format!("DMA info: {}", error.description()))?;
    let dma_window = raven_rt::map_mmio_mut(DMA_HANDLE, dma_size)
        .map_err(|error| format!("DMA map: {}", error.description()))?;
    let seam = RealSeam::new(
        MmioRegion::new(bar_window),
        DmaRegion::new(dma_window, dma_info.bus_addr),
        Irq::new(IRQ_HANDLE),
    );
    xlog!(
        "pi4-xhci: bar=0 size={} dma={} bus={:#x} vendor={:#06x} device={:#06x}",
        bar_size,
        dma_size,
        dma_info.bus_addr,
        vendor,
        device
    );

    let mut controller = Controller::new(seam).map_err(xhci_text)?;
    let capability = controller.capability();
    xlog!(
        "pi4-xhci: version={:#06x} slots={} ports={} ac64={} csz={} scratchpads={} dma_flags={:#x}",
        capability.hci_version,
        capability.max_slots,
        capability.max_ports,
        capability.ac64,
        controller.context_size(),
        controller.scratchpads(),
        dma_info.flags
    );
    let required = controller.required_dma_len();
    xlog!("pi4-xhci: DMA required={required} available={dma_size}");
    if dma_size < required {
        return Err(format!(
            "DMA buffer too small: required={required} available={dma_size} scratchpads={}",
            controller.scratchpads()
        ));
    }
    loop {
        controller
            .init()
            .map_err(|error| format!("controller init: {error}"))?;
        if let Err(error) = controller.no_op() {
            xlog!("pi4-xhci: No-op state={:x?}", controller.state());
            return Err(format!("No-op command: {error}"));
        }
        xlog!("pi4-xhci: command/event DMA verified");
        let port = wait_for_port(&mut controller)?;
        if let Err(error) = run_keyboard_session(&mut controller, port) {
            xlog!("pi4-xhci: keyboard session: {error}");
            xlog!("pi4-xhci: failure state={:x?}", controller.state());
            let _ = raven_rt::nanosleep(500_000_000);
        }
    }
}

/// Wait until a USB port reports a connected device, surviving an unplugged boot.
fn wait_for_port(controller: &mut Controller<RealSeam>) -> Result<u8, String> {
    let mut waiting = false;
    loop {
        match controller.wait_for_port(250) {
            Ok(port) => {
                xlog!("pi4-xhci: port={port} connected");
                return Ok(port);
            }
            Err(XhciError::NoPort) => {
                if !waiting {
                    xlog!("pi4-xhci: waiting for keyboard");
                    waiting = true;
                }
            }
            Err(error) => return Err(xhci_text(error)),
        }
    }
}

/// Enumerate the device on `port`, configure its HID keyboard endpoint and serve keys until it
/// disconnects or fails.
fn run_keyboard_session(controller: &mut Controller<RealSeam>, port: u8) -> Result<(), String> {
    let speed = controller
        .reset_port(port)
        .map_err(|error| format!("reset port {port}: {error}"))?;
    xlog!("pi4-xhci: port={port} reset speed={speed}");
    let slot = controller
        .enable_slot()
        .map_err(|error| format!("enable slot: {error}"))?;
    xlog!("pi4-xhci: slot={slot} enabled");
    controller
        .address_device(
            slot,
            port,
            speed,
            match speed {
                3 => 64,
                4 | 5 => 512,
                _ => 8,
            },
        )
        .map_err(|error| format!("address device slot={slot}: {error}"))?;
    xlog!("pi4-xhci: port={port} speed={speed} slot={slot} addressed");

    let mut pool = AddressPool::new();
    let mut enumerator = Enumerator::new();
    let info = {
        let mut transport = ControlAdapter {
            controller: &mut *controller,
        };
        enumerator
            .enumerate(&mut transport, &mut pool)
            .map_err(usb_text)?;
        let descriptor = enumerator.device().copied().ok_or("no device descriptor")?;
        let configuration = enumerator
            .configuration()
            .ok_or("no active configuration")?;
        let interface = configuration
            .interfaces
            .iter()
            .find(|interface| interface.descriptor.class == 3 && interface.descriptor.protocol == 1)
            .or_else(|| {
                configuration
                    .interfaces
                    .iter()
                    .find(|interface| interface.descriptor.class == 3)
            })
            .ok_or("no HID interface")?;
        let report_length = interface
            .class_specific
            .iter()
            .find_map(|raw| {
                (raw.get(1).copied() == Some(0x21))
                    .then(|| parse_hid_descriptor(raw).ok())
                    .flatten()
                    .map(|descriptor| descriptor.report_length)
            })
            .ok_or("no HID report descriptor")?;
        let endpoint = interface
            .endpoints
            .iter()
            .find(|endpoint| {
                endpoint.address.direction == EndpointDirection::In
                    && endpoint.transfer_type() == Some(TransferType::Interrupt)
            })
            .ok_or("no interrupt IN endpoint")?;
        (
            descriptor.vendor_id,
            descriptor.product_id,
            descriptor.class,
            interface.descriptor.number,
            report_length,
            endpoint.max_packet_size,
            endpoint.interval,
            endpoint.address.to_byte(),
        )
    };
    let (
        vendor_id,
        product_id,
        descriptor_class,
        interface_number,
        report_length,
        max_packet_size,
        interval,
        endpoint_byte,
    ) = info;
    controller
        .configure_interrupt(slot, port, speed, max_packet_size, interval)
        .map_err(xhci_text)?;
    xlog!(
        "pi4-xhci: device vendor={:#06x} product={:#06x} class={} hid={} report={} ep={:#04x}",
        vendor_id,
        product_id,
        descriptor_class,
        interface_number,
        report_length,
        endpoint_byte
    );

    let setup = raven_usb_core::SetupPacket {
        request_type: 0x81,
        request: 6,
        value: 0x2200,
        index: u16::from(interface_number),
        length: report_length,
    };
    let mut report = vec![0u8; usize::from(report_length)];
    let got = controller
        .control(setup.to_bytes(), &mut report, ControlDirection::In)
        .map_err(xhci_text)?;
    if got < report.len() {
        report.truncate(got);
    }
    let transport = HidTransport {
        controller: &mut *controller,
    };
    let mut service = KeyboardService::new(transport);
    service.init(&report).map_err(hid_text)?;
    xlog!("pi4-xhci: keyboard boot protocol ok");
    let result = serve_console(&mut service, port);
    let _ = service.detach();
    result
}

/// Keep the keyboard service alive and push decoded ASCII bytes into the `kbd:` console queue
/// until the device disconnects.
fn serve_console(service: &mut KeyboardService<HidTransport<'_>>, port: u8) -> Result<(), String> {
    const SERVE_TICK_NS: u64 = 10_000_000;
    xlog!("pi4-xhci: keyboard serving");
    let mut first = true;
    loop {
        let connected = service
            .ring_mut()
            .controller
            .port_connected(port)
            .unwrap_or(false);
        if !connected {
            xlog!("pi4-xhci: keyboard disconnected");
            return Ok(());
        }
        if let Err(error) = service.poll() {
            if matches!(error, HidError::NoDevice | HidError::NotInitialized) {
                xlog!("pi4-xhci: keyboard interrupted");
                return Ok(());
            }
            return Err(hid_text(error));
        }
        let mut console = [0u8; 8];
        let count = service.read_console(&mut console);
        if count > 0 {
            if first {
                xlog!("pi4-xhci: first keyboard bytes len={count}");
                first = false;
            }
            crate::kbd::push(console.get(..count).unwrap_or(&[]));
        }
        let _ = raven_rt::nanosleep(SERVE_TICK_NS);
    }
}

fn parse_args(args: raven_rt::Args) -> Result<(usize, usize), String> {
    let mut bar_size = 0usize;
    let mut dma_size = 0usize;
    for argument in args.iter().skip(1) {
        if let Some(value) = argument.strip_prefix("bar_size=") {
            bar_size = value
                .parse()
                .map_err(|_| format!("bad bar_size `{argument}`"))?;
        } else if let Some(value) = argument.strip_prefix("dma=") {
            dma_size = value.parse().map_err(|_| format!("bad dma `{argument}`"))?;
        }
    }
    Ok((bar_size, dma_size))
}

struct RealSeam {
    mmio: MmioRegion,
    dma: DmaRegion,
    irq: Irq,
    irq_pending: bool,
}

impl RealSeam {
    fn new(mmio: MmioRegion, dma: DmaRegion, irq: Irq) -> Self {
        Self {
            mmio,
            dma,
            irq,
            irq_pending: false,
        }
    }
}

impl Seam for RealSeam {
    fn read32(&mut self, offset: usize) -> Result<u32, XhciError> {
        self.mmio.read_u32(offset).map_err(|_| XhciError::Access)
    }
    fn write32(&mut self, offset: usize, value: u32) -> Result<(), XhciError> {
        self.mmio
            .write_u32(offset, value)
            .map_err(|_| XhciError::Access)
    }
    fn dma_bus(&self) -> u64 {
        self.dma.bus_address()
    }
    fn dma_len(&self) -> usize {
        self.dma.len()
    }
    fn dma_read_u32(&self, offset: usize) -> Result<u32, XhciError> {
        self.dma.read_u32(offset).map_err(|_| XhciError::Access)
    }
    fn dma_write_u32(&mut self, offset: usize, value: u32) -> Result<(), XhciError> {
        self.dma
            .write_u32(offset, value)
            .map_err(|_| XhciError::Access)
    }
    fn dma_read_u64(&self, offset: usize) -> Result<u64, XhciError> {
        self.dma.read_u64(offset).map_err(|_| XhciError::Access)
    }
    fn dma_write_u64(&mut self, offset: usize, value: u64) -> Result<(), XhciError> {
        self.dma
            .write_u64(offset, value)
            .map_err(|_| XhciError::Access)
    }
    fn dma_read_bytes(&self, offset: usize, out: &mut [u8]) -> Result<(), XhciError> {
        self.dma
            .read_bytes(offset, out)
            .map_err(|_| XhciError::Access)
    }
    fn dma_write_bytes(&mut self, offset: usize, data: &[u8]) -> Result<(), XhciError> {
        self.dma
            .write_bytes(offset, data)
            .map_err(|_| XhciError::Access)
    }
    fn publish(&self) {
        self.dma.publish();
    }
    fn acquire(&self) {
        self.dma.acquire();
    }
    fn delay_us(&mut self, micros: u32) {
        let _ = raven_rt::nanosleep(u64::from(micros) * 1000);
    }
    fn wait_irq(&mut self, timeout_ns: u64) {
        if let Ok(count) = self.irq.wait(timeout_ns)
            && count > 0
        {
            self.irq_pending = true;
        }
    }
    fn ack_irq(&mut self) {
        if self.irq_pending {
            let _ = self.irq.ack();
            self.irq_pending = false;
        }
    }
}

struct ControlAdapter<'a> {
    controller: &'a mut Controller<RealSeam>,
}

impl ControlTransport for ControlAdapter<'_> {
    fn control(&mut self, setup: SetupPacket, data: &mut [u8]) -> Result<usize, UsbError> {
        if setup.request == 5 && setup.is_standard() {
            return Ok(0);
        }
        let length = usize::from(setup.length);
        if data.len() != length {
            return Err(UsbError::Control(ControlError::LengthMismatch {
                expected: length,
                got: data.len(),
            }));
        }
        let direction = match setup.direction() {
            raven_usb_core::Direction::In => ControlDirection::In,
            raven_usb_core::Direction::Out if length == 0 => ControlDirection::NoData,
            raven_usb_core::Direction::Out => ControlDirection::Out,
        };
        self.controller
            .control(setup.to_bytes(), data, direction)
            .map_err(usb_control)
    }
}

struct HidTransport<'a> {
    controller: &'a mut Controller<RealSeam>,
}

impl TransferRing for HidTransport<'_> {
    fn control_out(&mut self, setup: HidSetup, data: &[u8]) -> Result<(), HidError> {
        let mut buffer = [0u8; 8];
        let take = data.len().min(buffer.len());
        if data.len() > buffer.len() {
            return Err(HidError::NoDevice);
        }
        buffer[..take].copy_from_slice(&data[..take]);
        let direction = if take == 0 {
            ControlDirection::NoData
        } else {
            ControlDirection::Out
        };
        self.controller
            .control(setup.encode(), &mut buffer[..take], direction)
            .map(|_| ())
            .map_err(|_| HidError::NoDevice)
    }

    fn control_in(&mut self, setup: HidSetup, data: &mut [u8]) -> Result<usize, HidError> {
        self.controller
            .control(setup.encode(), data, ControlDirection::In)
            .map_err(|_| HidError::NoDevice)
    }

    fn interrupt_in(&mut self, _endpoint: u8, length: usize) -> Result<(), HidError> {
        let length = u8::try_from(length).map_err(|_| HidError::NoDevice)?;
        self.controller
            .interrupt_in(length)
            .map_err(|_| HidError::NoDevice)
    }

    fn next_report(&mut self) -> Option<[u8; 8]> {
        loop {
            let event = self.controller.poll_event().ok().flatten()?;
            if event.kind() != TrbType::TransferEvent || event.endpoint() != EP1_DCI {
                continue;
            }
            if event.completion_code() != 1 && event.completion_code() != 13 {
                return None;
            }
            let mut report = [0u8; 8];
            self.controller.read_interrupt(&mut report).ok()?;
            return Some(report);
        }
    }
}

fn usb_control(error: XhciError) -> UsbError {
    if error == XhciError::Completion(6) {
        UsbError::Control(ControlError::Stall)
    } else {
        UsbError::Control(ControlError::Transport)
    }
}

fn xhci_text(error: XhciError) -> String {
    error.to_string()
}

fn usb_text(error: UsbError) -> String {
    error.to_string()
}

fn hid_text(error: HidError) -> String {
    match error {
        HidError::TooShort => "HID descriptor too short".to_string(),
        HidError::BadItem => "HID descriptor item is bad".to_string(),
        HidError::NotAKeyboard => "HID device is not a boot keyboard".to_string(),
        HidError::ShortReport => "HID report is short".to_string(),
        HidError::NotInitialized => "HID service is not initialized".to_string(),
        HidError::NoDevice => "HID transport failed".to_string(),
    }
}
