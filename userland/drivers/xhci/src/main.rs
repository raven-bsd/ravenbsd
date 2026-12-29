// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Guest xHCI driver for the QEMU `qemu-xhci` + `usb-kbd` path.
//!
//! `devd` grants BAR0, the function configuration page, a DMA buffer and the legacy IRQ. The
//! driver maps the BAR/DMA, initializes the controller through [`raven_xhci`], enumerates the
//! keyboard with the S61 USB core, configures the interrupt IN endpoint, fetches the HID report
//! descriptor and hands the transport to the S62 [`usb_hid::KeyboardService`]. The service selects
//! the boot protocol and primes one interrupt-IN transfer.
//!
//! The `serve` argument (the release driver table uses it) keeps the keyboard service alive for
//! the console session and pushes every decoded byte to the `usb-hid` `kbd:` scheme that `consd`
//! reads. Without `serve` the driver keeps the S67 one-shot enumeration transcript.
//!
//! S67 proves enumeration and the transport seam on QEMU; key injection and console/TTY delivery
//! are S63. The Pi/RP1 DWC3 register offset remains UNVERIFIED.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec;
    use core::sync::atomic::{AtomicU32, Ordering};

    use raven_abi::types::Handle;
    use raven_driver::{ConfigRegion, DmaRegion, Irq, MmioRegion};
    use raven_rt::console_println;
    use raven_rt::entry;
    use raven_scheme::Client;
    use raven_usb_core::SetupPacket;
    use raven_xhci::keyboard::{self, KeyboardBinding};
    use raven_xhci::{ControlDirection, Controller, MIN_DMA_LEN, Seam, XhciError};
    use usb_hid::{Error as HidError, KeyboardService, SetupPacket as HidSetup, TransferRing};

    entry!(main);

    /// `devd` grants resources in this order after the inherited handles.
    const BAR_HANDLE: Handle = Handle::new(3, 0);
    const CONFIG_HANDLE: Handle = Handle::new(4, 0);
    const DMA_HANDLE: Handle = Handle::new(5, 0);
    const IRQ_HANDLE: Handle = Handle::new(6, 0);

    /// Wire open flag for write access to the `kbd:` console queue.
    const OPEN_WRITE: u32 = 2;
    /// Bounded retries while the `usb-hid` service has not registered `kbd:` yet.
    const PUSH_ATTEMPTS: u8 = 5;
    /// Backoff between `kbd:` open attempts.
    const PUSH_RETRY_NS: u64 = 10_000_000;
    /// Idle pause between service-loop iterations.
    const SERVE_TICK_NS: u64 = 10_000_000;

    /// Bounded diagnostics: report the first failed `kbd:` open, never the keystrokes.
    static OPEN_FAILED: AtomicU32 = AtomicU32::new(0);

    fn main(args: raven_rt::Args) -> i32 {
        match run(args) {
            Ok(()) => 0,
            Err(message) => {
                raven_rt::console_eprintln!("xhci: {}", message);
                1
            }
        }
    }

    fn run(args: raven_rt::Args) -> Result<(), String> {
        let (bar_size, dma_size, serve) = parse_args(args)?;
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
        let dma_info = raven_rt::dma_info(DMA_HANDLE)
            .map_err(|error| format!("DMA info: {}", error.description()))?;
        let dma_window = raven_rt::map_mmio_mut(DMA_HANDLE, dma_size)
            .map_err(|error| format!("DMA map: {}", error.description()))?;
        let seam = RealSeam::new(
            MmioRegion::new(bar_window),
            DmaRegion::new(dma_window, dma_info.bus_addr),
            Irq::new(IRQ_HANDLE),
        );
        console_println!(
            "xhci: bar=0 size={} dma={} bus={:#x} vendor={:#06x} device={:#06x}",
            bar_size,
            dma_size,
            dma_info.bus_addr,
            vendor,
            device
        );

        let mut controller = Controller::new(seam).map_err(xhci_text)?;
        let capability = controller.capability();
        console_println!(
            "xhci: version={:#06x} slots={} ports={} csz={}",
            capability.hci_version,
            capability.max_slots,
            capability.max_ports,
            u8::from(capability.csz)
        );
        let required = controller.required_dma_len();
        if dma_size < required {
            return Err(format!(
                "DMA buffer too small: required={required} available={dma_size} scratchpads={}",
                controller.scratchpads()
            ));
        }
        controller.init().map_err(xhci_text)?;
        let port = controller.wait_for_port(2000).map_err(xhci_text)?;
        let speed = controller.reset_port(port).map_err(xhci_text)?;
        console_println!("xhci: port={port} speed={speed}");
        let slot = controller.enable_slot().map_err(xhci_text)?;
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
            .map_err(xhci_text)?;
        console_println!("xhci: slot={slot} addressed");
        if args.iter().any(|a| matches!(a, "probe-pcm" | "serve-pcm")) {
            return probe_pcm(&mut controller, args.iter().any(|a| a == "serve-pcm"));
        }

        let binding = keyboard::discover(&mut controller, true, |message| {
            console_println!("xhci: {message}")
        })?;
        let descriptor = binding.device;
        console_println!(
            "xhci: device vendor={:#06x} product={:#06x} class={} configs={} interfaces={}",
            descriptor.vendor_id,
            descriptor.product_id,
            descriptor.class,
            descriptor.num_configurations,
            binding.interfaces
        );
        let report_length = binding.report_length;
        controller
            .configure_interrupt_endpoint(binding.endpoint, binding.max_packet, binding.interval)
            .map_err(xhci_text)?;
        console_println!(
            "xhci: hid interface={} report={} ep={:#04x}",
            binding.interface,
            report_length,
            binding.endpoint
        );

        let setup = SetupPacket {
            request_type: 0x81,
            request: 6,
            value: 0x2200,
            index: u16::from(binding.interface),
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
            controller,
            binding,
        };
        let mut service = KeyboardService::new(transport);
        service.init(&report).map_err(hid_text)?;
        console_println!("usb-keyboard: boot protocol ok");
        if serve {
            return serve_console(&mut service);
        }
        let mut queued = 0usize;
        for _ in 0..8 {
            let transport = service.ring_mut();
            if !transport.binding.connected(&mut transport.controller)? {
                return Err("keyboard disconnected".into());
            }
            queued = queued.saturating_add(service.poll().map_err(hid_text)?);
            if service.console_len() >= 4 {
                break;
            }
        }
        let mut console = [0u8; 8];
        let count = service.read_console(&mut console);
        console_println!("usb-keyboard: enumerated keys={queued}");
        console_println!("usb-keyboard: console hex={:02x?}", &console[..count]);
        console_println!("usb-keyboard: ok");
        Ok(())
    }

    /// Exercise a USB playback function with the mixer or the QEMU test signal.
    fn probe_pcm(c: &mut Controller<RealSeam>, serve: bool) -> Result<(), String> {
        let mut bus = keyboard::Bus::new(c, true, &mut |s| console_println!("usb-pcm: {s}"))?;
        bus.scan(
            c,
            true,
            |s| console_println!("usb-pcm: {s}"),
            |_, _| true,
            |_| {},
        )?;
        let key = bus.devices().find_map(|d| d.keyboard).filter(|_| !serve);
        let audio = bus
            .devices()
            .find(|d| {
                d.device.configuration().is_some_and(|cfg| {
                    raven_usb_audio::function::discover(cfg)
                        .iter()
                        .any(|a| !a.capture())
                })
            })
            .ok_or("no playback function")?;
        let slot = audio.slot;
        let dev = &audio.device;
        c.select_device(slot).map_err(xhci_text)?;
        let cfg = dev.configuration().ok_or("no config")?;
        let mut claims = raven_usb_core::claims::Claims::default();
        claims.attach(slot, cfg.clone());
        let mut alts = raven_usb_audio::function::discover(cfg);
        for alt in alts.iter_mut().filter(|a| !a.capture()) {
            if let Err(e) = xhci::streaming::read_rates(c, alt) {
                console_println!(
                    "usb-pcm: interface={} clock request failed: {e}",
                    alt.interface
                );
            }
        }
        let alt = alts
            .iter()
            .find(|a| {
                !a.capture()
                    && a.channels == 2
                    && a.bytes == 2
                    && raven_xhci::controller::periodic::interval(c.speed(), a.endpoint.interval)
                        .ok()
                        .and_then(|i| a.negotiate(48000, i))
                        .is_some()
            })
            .ok_or("no stereo PCM16")?;
        console_println!(
            "usb-pcm: interface={} alt={} endpoint={} speed={}",
            alt.interface,
            alt.alternate,
            alt.endpoint.address.to_byte(),
            c.speed()
        );
        let mut stream = xhci::streaming::open(c, &mut claims, slot, alt, 48000)
            .map_err(|e| format!("open: {e}"))?;
        let mut controls = xhci::feature::Controls::probe(c, alt);
        if serve {
            let id = xhci::streaming::identity(c, dev.device().ok_or("device")?, alt.interface);
            let mut pcm = xhci::pcm::Playback::new(24, id)
                .map_err(|e| format!("PCM: {}", e.description()))?;
            raven_rt::thread::spawn(xhci::pcm::serve, 0, 65536)
                .map_err(|e| e.description().to_string())?;
            loop {
                if let Some(ctrl) = controls.as_mut() {
                    pcm.controls(c, ctrl);
                }
                pcm.refill(c, &mut stream).map_err(xhci_text)?;
                c.service_periodic(2_000_000).map_err(xhci_text)?;
            }
        }
        let mut keys = 0;
        if let Some(k) = key {
            c.select_device(k.slot).map_err(xhci_text)?;
            c.configure_interrupt_endpoint(k.endpoint, k.max_packet, k.interval)
                .map_err(xhci_text)?;
            c.control_no_data([0x21, 11, 0, 0, k.interface, 0, 0, 0])
                .map_err(xhci_text)?;
            c.interrupt_in(8).map_err(xhci_text)?;
        }
        let mut phase = 0;
        let mut tone = |bytes: &mut [u8]| {
            for frame in bytes.chunks_exact_mut(4) {
                phase = (phase + 440) % 48000;
                let sample = if phase < 24000 { 3000i16 } else { -3000 };
                frame[..2].copy_from_slice(&sample.to_le_bytes());
                frame[2..].copy_from_slice(&sample.to_le_bytes());
            }
        };
        let mut queued = 0;
        let mut frames = 0;
        for _ in 0..24 {
            stream.queue_output(c, &mut tone).map_err(xhci_text)?;
            queued += 1;
        }
        if key.is_some() {
            console_println!("usb-pcm: HID and PCM queued");
        }
        for _ in 0..6000 {
            c.service_periodic(2_000_000).map_err(xhci_text)?;
            if let Some(k) = key
                && let Some(event) = c.poll_event().map_err(xhci_text)?
                && event.slot() == k.slot
                && event.endpoint() == c.interrupt_dci()
                && event.completion_code() == 1
            {
                let mut report = [0; 8];
                c.read_interrupt(&mut report).map_err(xhci_text)?;
                if report[2] != 0 {
                    keys += 1;
                }
                c.interrupt_in(8).map_err(xhci_text)?;
            }
            while let Some(n) = stream.reap(c, &mut []).map_err(xhci_text)? {
                frames += n / 4;
                if queued < 2000 {
                    stream.queue_output(c, &mut tone).map_err(xhci_text)?;
                    queued += 1;
                }
            }
            if stream.completed + stream.missed >= 2000 {
                break;
            }
        }
        console_println!(
            "usb-pcm: completed={} frames={frames} missed={}",
            stream.completed,
            stream.missed
        );
        stream
            .close(c, &mut claims)
            .map_err(|e| format!("close: {e}"))?;
        if let Some(k) = key {
            console_println!("usb-pcm: keyboard presses={keys}");
            if slot != k.slot {
                c.disable_slot(k.slot).map_err(xhci_text)?;
            }
        }
        c.disable_slot(slot).map_err(xhci_text)?;
        Ok(())
    }

    fn serve_console(service: &mut KeyboardService<HidTransport>) -> Result<(), String> {
        console_println!("usb-keyboard: serving");
        let mut first = true;
        let mut mode_file = usb_hid::modes::open();
        let mut terminal_modes = usb_hid::TerminalModes::default();
        loop {
            usb_hid::modes::refresh(&mut mode_file, &mut terminal_modes);
            service.set_terminal_modes(terminal_modes);
            service
                .poll_and_tick(usb_hid::clock::monotonic_ns())
                .map_err(hid_text)?;
            let mut console = [0u8; 8];
            let count = service.read_console(&mut console);
            if count > 0 {
                if first {
                    console_println!("usb-keyboard: first console bytes len={count}");
                    first = false;
                }
                push_console(&console[..count]);
            }
            let _ = raven_rt::nanosleep(SERVE_TICK_NS);
        }
    }

    /// Push decoded ASCII bytes to the `usb-hid` `kbd:` service.
    fn push_console(bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let client = Client::new();
        let mut error = None;
        for _ in 0..PUSH_ATTEMPTS {
            match client.open("kbd:console", OPEN_WRITE) {
                Ok(handle) => {
                    let _ = client.write(handle, 0, bytes);
                    let _ = client.close(handle);
                    return;
                }
                Err(open) => error = Some(open),
            }
            let _ = raven_rt::nanosleep(PUSH_RETRY_NS);
        }
        if OPEN_FAILED.fetch_add(1, Ordering::Relaxed) == 0 {
            let text = error.map_or("none", |error| error.description());
            console_println!("usb-keyboard: kbd open failed: {text}");
        }
    }

    fn parse_args(args: raven_rt::Args) -> Result<(usize, usize, bool), String> {
        let mut bar_size = 0usize;
        let mut dma_size = 0usize;
        let mut serve = false;
        for argument in args.iter().skip(1) {
            if let Some(value) = argument.strip_prefix("bar_size=") {
                bar_size = value
                    .parse()
                    .map_err(|_| format!("bad bar_size `{argument}`"))?;
            } else if let Some(value) = argument.strip_prefix("dma=") {
                dma_size = value.parse().map_err(|_| format!("bad dma `{argument}`"))?;
            } else if argument == "serve" {
                serve = true;
            }
        }
        Ok((bar_size, dma_size, serve))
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

    struct HidTransport {
        controller: Controller<RealSeam>,
        binding: KeyboardBinding,
    }

    impl TransferRing for HidTransport {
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
                .control(
                    self.binding.hid_setup(setup).encode(),
                    &mut buffer[..take],
                    direction,
                )
                .map(|_| ())
                .map_err(|_| HidError::NoDevice)
        }

        fn control_in(&mut self, setup: HidSetup, data: &mut [u8]) -> Result<usize, HidError> {
            self.controller
                .control(
                    self.binding.hid_setup(setup).encode(),
                    data,
                    ControlDirection::In,
                )
                .map_err(|_| HidError::NoDevice)
        }

        fn interrupt_in(&mut self, _endpoint: u8, length: usize) -> Result<(), HidError> {
            let length = u8::try_from(length).map_err(|_| HidError::NoDevice)?;
            self.controller
                .interrupt_in(length)
                .map_err(|_| HidError::NoDevice)
        }

        fn next_report(&mut self) -> Option<[u8; 8]> {
            let event = self.controller.wait_interrupt().ok()?;
            if event.completion_code() != 1 && event.completion_code() != 13 {
                return None;
            }
            let mut report = [0u8; 8];
            self.controller.read_interrupt(&mut report).ok()?;
            Some(report)
        }
    }

    fn xhci_text(error: XhciError) -> String {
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
}

#[cfg(not(target_os = "none"))]
fn main() {}
