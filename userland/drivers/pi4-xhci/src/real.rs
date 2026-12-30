// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The real BAR/DMA/IRQ path for the Pi 4 xHCI function.
//!
//! The driver maps BAR0, the function configuration page, a DMA buffer and the legacy IRQ, then
//! drives the standard xHCI controller through `raven-xhci`. BAR access,
//! command/event DMA, nested-hub HID input and HDMI login are board-verified; dedicated IRQ delivery is not.
//! The `pi4-usb` qtest uses the D1 model path; real hub traffic is covered by `usb-keyboard-hub`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;

use raven_abi::types::Handle;
use raven_driver::{ConfigRegion, DmaRegion, Irq, MmioRegion};
use raven_xhci::keyboard::{self, KeyboardBinding};
use raven_xhci::{ControlDirection, Controller, MIN_DMA_LEN, Seam, TrbType, XhciError};
use usb_hid::{Error as HidError, KeyboardService, SetupPacket as HidSetup, TransferRing};

use crate::keyboard::{hid_text, serve_console};
use xhci::capture::device as mic;

const BAR_HANDLE: Handle = Handle::new(3, 0);
const CONFIG_HANDLE: Handle = Handle::new(4, 0);
const DMA_HANDLE: Handle = Handle::new(5, 0);
const IRQ_HANDLE: Handle = Handle::new(6, 0);

fn log_line(arguments: core::fmt::Arguments<'_>) {
    // Retain hotplug and failure diagnostics without interrupting the terminal owner.
    let text = format!("{arguments}\n");
    let _ = raven_rt::sys::log_write(text.as_bytes());
}

macro_rules! xlog {
    ($($arg:tt)*) => {{
        if cfg!(feature = "usb-debug") { log_line(format_args!($($arg)*)); }
    }};
}

pub fn run(args: raven_rt::Args) -> Result<(), String> {
    xlog!("pi4-xhci: driver starting");
    let _ = crate::kbd::status(usb_hid::startup::KeyboardStatus::default());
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
    let mut pcm = None;
    raven_rt::thread::spawn(xhci::pcm::serve, 0, 65536).map_err(|e| e.description().to_string())?;
    loop {
        xlog!("pi4-xhci: controller initializing");
        controller
            .init()
            .map_err(|error| format!("controller init: {error}"))?;
        xlog!("pi4-xhci: controller running");
        if cfg!(feature = "usb-debug") {
            if let Err(error) = controller.no_op() {
                xlog!("pi4-xhci: No-op state={:x?}", controller.state());
                return Err(format!("No-op command: {error}"));
            }
            xlog!("pi4-xhci: command/event DMA verified");
        }
        let port = wait_for_port(&mut controller)?;
        let session = run_keyboard_session(&mut controller, port, &mut pcm);
        mic::detach();
        if let Some(pcm) = pcm.as_mut() {
            pcm.offline();
        }
        if let Err(error) = session {
            log_line(format_args!("keyboard: initialization failed: {error}"));
            xlog!("pi4-xhci: failure state={:x?}", controller.state());
            // A stable unsupported device will not become a keyboard after another HC reset.
            xlog!("pi4-xhci: waiting for unplug before retry");
            while controller.port_connected(port).unwrap_or(false) {
                let _ = raven_rt::nanosleep(250_000_000);
            }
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
                    log_line(format_args!("pi4-xhci: waiting for keyboard"));
                    waiting = true;
                }
            }
            Err(error) => return Err(xhci_text(error)),
        }
    }
}

/// Enumerate the device on `port`, configure its HID keyboard endpoint and serve keys until it
/// disconnects or fails.
fn run_keyboard_session(
    controller: &mut Controller<RealSeam>,
    port: u8,
    pcm: &mut Option<xhci::pcm::Playback>,
) -> Result<(), String> {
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

    let bus = keyboard::Bus::new(controller, cfg!(feature = "usb-debug"), &mut |message| {
        raven_rt::console_println!("usb: {message}")
    })?;
    let mut devices = Devices {
        bus,
        pcm,
        claims: Default::default(),
        play: None,
        controls: None,
        buttons: None,
        input: None,
        recording: None,
        next_scan: 0,
        keyboard_slot: None,
        retry_root: false,
    };
    // The hub and audio interfaces outlive individual keyboard bindings.
    // Only losing the root attachment ends this controller session.
    while controller.port_connected(port).map_err(xhci_text)? {
        devices.poll(controller)?;
        let binding = devices.bus.devices().find_map(|d| d.keyboard);
        if let Some(binding) = binding {
            controller.select_device(binding.slot).map_err(xhci_text)?;
            devices.keyboard_slot = Some(binding.slot);
            if let Err(error) = run_bound_keyboard(controller, binding, &mut devices) {
                let _ = crate::kbd::status(usb_hid::startup::KeyboardStatus::default());
                log_line(format_args!("keyboard: setup failed: {error}"));
            }
            if devices.retry_root {
                return Ok(());
            }
            // A failed binding still owns its ring until Disable Slot.
            while devices.keyboard_slot.is_some() {
                if !controller.port_connected(port).map_err(xhci_text)? {
                    return Ok(());
                }
                devices.poll(controller)?;
                let _ = raven_rt::nanosleep(10_000_000);
            }
            continue;
        }
        if devices.play.is_some() || devices.recording.is_some() {
            controller.service_periodic(2_000_000).map_err(xhci_text)?;
        } else {
            let _ = raven_rt::nanosleep(50_000_000);
        }
    }
    log_line(format_args!("usb: root port {port} disconnected"));
    Ok(())
}

struct Devices<'a> {
    keyboard_slot: Option<u8>,
    retry_root: bool,
    bus: keyboard::Bus,
    pcm: &'a mut Option<xhci::pcm::Playback>,
    claims: raven_usb_core::claims::Claims,
    play: Option<(u8, xhci::streaming::Stream)>,
    controls: Option<xhci::feature::Controls>,
    buttons: Option<Buttons>,
    input: Option<(u8, raven_usb_audio::function::Alternate, u32)>,
    recording: Option<(u64, xhci::streaming::Stream)>,
    next_scan: u64,
}

struct Buttons {
    claim: raven_usb_core::claims::Claim,
    pipe: raven_xhci::controller::periodic::Handle,
    layout: raven_usb_hid::descriptor::VolumeButtons,
}

impl Buttons {
    fn attach(
        c: &mut Controller<RealSeam>,
        claims: &mut raven_usb_core::claims::Claims,
        slot: u8,
        interface: &raven_usb_core::Interface,
    ) -> Option<Self> {
        let d = &interface.descriptor;
        if d.class != 3 || d.alternate != 0 || d.subclass == 1 {
            return None;
        }
        let length = interface
            .class_specific
            .iter()
            .find_map(|raw| raven_usb_hid::parse_hid_descriptor(raw).ok())?
            .report_length;
        if !(1..=4096).contains(&length) {
            return None;
        }
        let ep = interface.endpoints.iter().find(|e| {
            e.address.direction == raven_usb_core::descriptor::Direction::In
                && e.transfer_type() == Some(raven_usb_core::TransferType::Interrupt)
        })?;
        let setup = raven_usb_core::SetupPacket {
            request_type: 0x81,
            request: 6,
            value: 0x2200,
            index: u16::from(d.number),
            length,
        };
        let mut bytes = vec![0; usize::from(length)];
        let claim = claims.claim(slot, d.number)?;
        let binding = (|| {
            let n = c
                .control(setup.to_bytes(), &mut bytes, ControlDirection::In)
                .ok()?;
            if n != bytes.len() {
                return None;
            }
            let layout = raven_usb_hid::descriptor::VolumeButtons::discover(&bytes)?;
            let pipe = c
                .open_interrupt_in(claims, &claim, 0, ep.address.to_byte())
                .ok()?;
            if c.submit_iso(&pipe, None).is_err() {
                let _ = c.close_iso(pipe);
                return None;
            }
            Some((pipe, layout))
        })();
        let Some((pipe, layout)) = binding else {
            claims.release(claim);
            return None;
        };
        log_line(format_args!(
            "hid: consumer volume interface={} endpoint={:#x}",
            d.number,
            ep.address.to_byte()
        ));
        Some(Self {
            claim,
            pipe,
            layout,
        })
    }

    fn poll(&mut self, c: &mut Controller<RealSeam>) -> Result<Option<(i8, bool)>, XhciError> {
        let mut bytes = [0; 1024];
        let Some(done) = c.reap_iso(&self.pipe, &mut bytes)? else {
            return Ok(None);
        };
        if !matches!(done.code, 1 | 13) {
            return Err(XhciError::Completion(done.code));
        }
        c.submit_iso(&self.pipe, None)?;
        Ok(self.layout.update(&bytes[..done.actual]))
    }
}
impl Devices<'_> {
    fn poll(&mut self, c: &mut Controller<RealSeam>) -> Result<(), String> {
        c.service_periodic(0).map_err(xhci_text)?;
        let now = usb_hid::clock::monotonic_ns();
        if now >= self.next_scan {
            self.next_scan = now.saturating_add(250_000_000);
            self.bus.scan(
                c,
                cfg!(feature = "usb-debug"),
                |s| log_line(format_args!("usb: {s}")),
                |_, d| {
                    d.keyboard.is_some()
                        || d.device
                            .configuration()
                            .is_some_and(|cfg| !raven_usb_audio::function::discover(cfg).is_empty())
                },
                |slot| {
                    if self.keyboard_slot == Some(slot) {
                        self.keyboard_slot = None;
                        log_line(format_args!("keyboard: detached slot={slot}"));
                    }
                    self.claims.detach(slot);
                    if self
                        .buttons
                        .as_ref()
                        .is_some_and(|b| b.claim.slot() == slot)
                    {
                        self.buttons = None;
                    }
                    if self.input.as_ref().is_some_and(|p| p.0 == slot) {
                        self.input = None;
                        self.recording = None;
                        mic::detach();
                    }
                    if self.play.as_ref().is_some_and(|p| p.0 == slot) {
                        self.play = None;
                        if let Some(pcm) = self.pcm.as_mut() {
                            pcm.offline();
                        }
                        log_line(format_args!("usbpcm: disconnected"));
                    }
                },
            )?;
            for d in self.bus.devices() {
                if self.play.is_some() && self.input.is_some() {
                    break;
                }
                let Some(cfg) = d.device.configuration() else {
                    continue;
                };
                if !self.claims.attach(d.slot, cfg.clone()) {
                    continue;
                }
                c.select_device(d.slot).map_err(xhci_text)?;
                let mut alts = raven_usb_audio::function::discover(cfg);
                alts.sort_unstable_by_key(|a| a.capture());
                for mut alt in alts {
                    if alt.bytes != 2
                        || (alt.capture() && self.input.is_some())
                        || (!alt.capture() && (self.play.is_some() || alt.channels != 2))
                    {
                        continue;
                    }
                    if xhci::streaming::read_rates(c, &mut alt).is_err() {
                        continue;
                    }
                    if alt.capture() {
                        let Ok(period) = raven_xhci::controller::periodic::interval(
                            c.speed(),
                            alt.endpoint.interval,
                        ) else {
                            continue;
                        };
                        let shared = self
                            .play
                            .as_ref()
                            .filter(|(_, stream)| stream.shares_clock(d.slot, &alt))
                            .map(|(_, stream)| stream.format.rate_hz);
                        let Some(rate) = shared
                            .into_iter()
                            .chain(alt.rates.iter().map(|r| r.min).filter(|_| shared.is_none()))
                            .find(|&hz| alt.negotiate(hz, period).is_some())
                        else {
                            continue;
                        };
                        let id = xhci::streaming::identity(
                            c,
                            d.device.device().ok_or("device")?,
                            alt.interface,
                        );
                        mic::attach(id, rate, alt.channels);
                        self.input = Some((d.slot, alt, rate));
                        continue;
                    }
                    match xhci::streaming::open(c, &mut self.claims, d.slot, &alt, 48000) {
                        Ok(stream) => {
                            let id = xhci::streaming::identity(
                                c,
                                d.device.device().ok_or("device")?,
                                alt.interface,
                            );
                            let name = xhci::streaming::product_name(
                                c,
                                d.device.device().ok_or("device")?,
                            );
                            xhci::pcm::set_name(name.as_deref());
                            if let Some(pcm) = self.pcm.as_mut() {
                                pcm.online(id);
                            } else {
                                *self.pcm = Some(
                                    xhci::pcm::Playback::new(24, id)
                                        .map_err(|e| e.description().to_string())?,
                                );
                            }
                            log_line(format_args!(
                                "usbpcm: playback {} Hz {} channels interface={} alt={} endpoint={:#x}",
                                stream.format.rate_hz,
                                stream.format.channels,
                                alt.interface,
                                alt.alternate,
                                alt.endpoint.address.to_byte()
                            ));
                            self.controls = xhci::feature::Controls::probe(c, &alt);
                            self.play = Some((d.slot, stream));
                            self.buttons = cfg
                                .interfaces
                                .iter()
                                .find_map(|i| Buttons::attach(c, &mut self.claims, d.slot, i));
                        }
                        Err(e) => log_line(format_args!("usbpcm: open failed: {e}")),
                    }
                }
            }
        }
        if let (Some((slot, stream)), Some(pcm)) = (&mut self.play, self.pcm.as_mut()) {
            if let Some(buttons) = self.buttons.as_mut() {
                match buttons.poll(c) {
                    Ok(Some((delta, mute))) => {
                        pcm.volume_event(delta, mute);
                        log_line(format_args!(
                            "hid: consumer volume step={delta} mute={mute}"
                        ));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        log_line(format_args!("hid: consumer input stopped: {e}"));
                        if let Some(b) = self.buttons.take() {
                            let _ = c.close_iso(b.pipe);
                            self.claims.release(b.claim);
                        }
                    }
                }
            }
            if let Some(controls) = self.controls.as_mut() {
                c.select_device(*slot).map_err(xhci_text)?;
                pcm.controls(c, controls);
            }
            if let Err(e) = pcm.refill(c, stream) {
                log_line(format_args!("usbpcm: refill stopped: {e}"));
                pcm.offline();
                if let Some((_, stream)) = self.play.take() {
                    let _ = stream.close(c, &mut self.claims);
                }
            }
        }
        if let Err(e) = self.capture(c) {
            log_line(format_args!("usbmic: stopped: {e}"));
            if let Some((_, stream)) = self.recording.take() {
                let _ = stream.close(c, &mut self.claims);
            }
            self.input = None;
            mic::detach();
        }
        Ok(())
    }

    fn capture(&mut self, c: &mut Controller<RealSeam>) -> Result<(), XhciError> {
        let token = mic::request();
        if self.recording.as_ref().is_some_and(|r| r.0 != token) {
            let (_, stream) = self.recording.take().unwrap();
            stream.close(c, &mut self.claims)?;
        }
        if token == 0 {
            return Ok(());
        }
        if self.recording.is_none() {
            let Some((slot, alt, hz)) = &self.input else {
                return Ok(());
            };
            let stream = xhci::streaming::open(c, &mut self.claims, *slot, alt, *hz)?;
            self.recording = Some((token, stream));
            for _ in 0..24 {
                self.recording.as_ref().unwrap().1.queue_input(c)?;
            }
        }
        let (_, stream) = self.recording.as_mut().unwrap();
        let mut bytes = [0; 1024];
        while let Some(n) = stream.reap(c, &mut bytes)? {
            mic::push(token, &bytes[..n], n / stream.format.frame_bytes() as usize);
            stream.queue_input(c)?;
        }
        Ok(())
    }
}

fn run_bound_keyboard(
    controller: &mut Controller<RealSeam>,
    binding: KeyboardBinding,
    devices: &mut Devices<'_>,
) -> Result<(), String> {
    controller
        .configure_interrupt_endpoint(binding.endpoint, binding.max_packet, binding.interval)
        .map_err(xhci_text)?;
    xlog!(
        "pi4-xhci: device vendor={:#06x} product={:#06x} class={} hid={} report={} ep={:#04x}",
        binding.device.vendor_id,
        binding.device.product_id,
        binding.device.class,
        binding.interface,
        binding.report_length,
        binding.endpoint
    );

    let setup = raven_usb_core::SetupPacket {
        request_type: 0x81,
        request: 6,
        value: 0x2200,
        index: u16::from(binding.interface),
        length: binding.report_length,
    };
    let mut report = vec![0u8; usize::from(binding.report_length)];
    let got = controller
        .control(setup.to_bytes(), &mut report, ControlDirection::In)
        .map_err(xhci_text)?;
    if got < report.len() {
        report.truncate(got);
    }
    let transport = HidTransport {
        controller: &mut *controller,
        binding,
        devices,
    };
    let mut service = KeyboardService::new(transport);
    service.init(&report).map_err(hid_text)?;
    xlog!("pi4-xhci: keyboard boot protocol ok");
    log_line(format_args!(
        "keyboard: {} {:04x}:{:04x} ready ({} hubs)",
        if binding.device.vendor_id == 0x05ac {
            "Apple"
        } else {
            "USB"
        },
        binding.device.vendor_id,
        binding.device.product_id,
        binding.hub_count()
    ));
    crate::kbd::status(usb_hid::startup::KeyboardStatus {
        ready: true,
        vendor: binding.device.vendor_id,
        product: binding.device.product_id,
    })
    .map_err(|e| format!("publish keyboard readiness: {}", e.description()))?;
    xlog!("pi4-xhci: keyboard serving");
    let mut mode_file = usb_hid::modes::open();
    let mut terminal_modes = usb_hid::TerminalModes::default();
    let result = serve_console(
        &mut service,
        |transport| {
            Ok(!transport.devices.retry_root
                && transport.devices.keyboard_slot == Some(transport.binding.slot)
                && transport
                    .controller
                    .port_connected(transport.binding.root_port)
                    .map_err(xhci_text)?)
        },
        crate::kbd::push,
        || {
            usb_hid::modes::refresh(&mut mode_file, &mut terminal_modes);
            terminal_modes
        },
        usb_hid::clock::monotonic_ns,
        |ns| {
            let _ = raven_rt::nanosleep(ns);
        },
    );
    xlog!("pi4-xhci: keyboard service stopped");
    let _ = crate::kbd::status(usb_hid::startup::KeyboardStatus::default());
    let _ = service.detach();
    result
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

struct HidTransport<'a, 'b> {
    controller: &'a mut Controller<RealSeam>,
    binding: KeyboardBinding,
    devices: &'a mut Devices<'b>,
}

impl HidTransport<'_, '_> {
    fn select_keyboard(&mut self) -> Result<(), HidError> {
        if self.devices.keyboard_slot != Some(self.binding.slot) {
            return Err(HidError::NoDevice);
        }
        self.controller
            .select_device(self.binding.slot)
            .map_err(|_| HidError::NoDevice)
    }

    fn recover(&mut self) {
        self.devices.retry_root = !self.devices.bus.retry_leaf(self.binding.slot);
        self.devices.next_scan = 0;
    }
}

impl TransferRing for HidTransport<'_, '_> {
    fn control_out(&mut self, setup: HidSetup, data: &[u8]) -> Result<(), HidError> {
        self.select_keyboard()?;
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
            .control(
                self.binding.hid_setup(setup).encode(),
                &mut buffer[..take],
                direction,
            )
            .map(|_| ())
            .map_err(|_| HidError::NoDevice)
    }

    fn control_in(&mut self, setup: HidSetup, data: &mut [u8]) -> Result<usize, HidError> {
        self.select_keyboard()?;
        self.controller
            .control(
                self.binding.hid_setup(setup).encode(),
                data,
                ControlDirection::In,
            )
            .map_err(|_| HidError::NoDevice)
    }

    fn interrupt_in(&mut self, _endpoint: u8, length: usize) -> Result<(), HidError> {
        self.select_keyboard()?;
        let length = u8::try_from(length).map_err(|_| HidError::NoDevice)?;
        if let Err(error) = self.controller.interrupt_in(length) {
            log_line(format_args!(
                "keyboard: interrupt submission failed: {error}"
            ));
            self.recover();
            return Err(HidError::NoDevice);
        }
        Ok(())
    }

    fn next_report(&mut self) -> Option<[u8; 8]> {
        if let Err(error) = self.devices.poll(self.controller) {
            log_line(format_args!("usb: poll failed: {error}"));
            return None;
        }
        self.select_keyboard().ok()?;
        loop {
            let event = self.controller.poll_event().ok().flatten()?;
            if event.kind() != TrbType::TransferEvent
                || event.endpoint() != self.controller.interrupt_dci()
                || event.slot() != self.binding.slot
            {
                continue;
            }
            if event.completion_code() != 1 && event.completion_code() != 13 {
                log_line(format_args!(
                    "keyboard: slot={} interrupt completion={} recovering",
                    self.binding.slot,
                    event.completion_code()
                ));
                self.recover();
                return None;
            }
            let mut report = [0u8; 8];
            if let Err(error) = self.controller.read_interrupt(&mut report) {
                log_line(format_args!("keyboard: interrupt read failed: {error}"));
                self.recover();
                return None;
            }
            return Some(report);
        }
    }
}

fn xhci_text(error: XhciError) -> String {
    error.to_string()
}
