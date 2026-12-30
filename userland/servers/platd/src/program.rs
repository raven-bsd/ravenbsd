// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `platd` startup: select the fake or hardware backend and serve `plat:`.

use alloc::boxed::Box;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_plat::{FakePlatform, Platform};
use raven_platd::{aux::OwnedAux, resources};
use raven_rt::console_println;
use raven_rt::entry;
use raven_scheme::{Server, SpinLock};

use crate::handler::PlatHandler;
use crate::hardware::{PiPlatform, SharedMailbox};
use raven_pi4::bluetooth::ShutdownGpio;

entry!(main);

// Keep the successful probe's exclusive pair with the mailbox owner.
// The identification thread never holds the mailbox while waiting for HCI.
static AUX: SpinLock<Option<(OwnedAux, SharedMailbox, ShutdownGpio)>> = SpinLock::new(None);

fn main(args: raven_rt::Args) -> i32 {
    #[cfg(feature = "bluetooth-service")]
    if args.get(1) == Some("hci-check") {
        return match crate::hci_check::run() {
            Ok(()) => 0,
            Err(error) => {
                console_println!("bthost: transport check failed: {error:?}");
                1
            }
        };
    }
    if args.get(1) == Some("sdio-probe") {
        let Some(board) = args.get(2) else {
            return 1;
        };
        return match raven_platd::sdio_probe::run(board) {
            Ok(()) => 0,
            Err(error) => {
                console_println!("platd: sdio-probe deferred: {}", error.description());
                1
            }
        };
    }
    let fake = args
        .iter()
        .any(|argument| argument == "fake" || argument.starts_with("fake="));
    let (backend, mut aux_thread): (Box<dyn Platform>, _) = if fake {
        (Box::new(FakePlatform::new()), None)
    } else {
        match hardware_backend(&args) {
            Ok((platform, thread, Some(link))) => {
                if let Err(error) = link.run(platform, thread) {
                    console_println!("platd: VCHIQ event loop: {}", error.description());
                }
                return 1;
            }
            Ok((platform, thread, None)) => (Box::new(platform), thread),
            Err(error) => {
                console_println!(
                    "platd: hardware backend unavailable: {}",
                    error.description()
                );
                return 1;
            }
        }
    };
    let mut server = match Server::register("plat") {
        Ok(server) => server,
        Err(error) => {
            console_println!("platd: {}", error.description());
            return 1;
        }
    };
    console_println!(
        "platd: ready backend={}",
        if fake { "fake" } else { "hardware" }
    );
    let mut handler = PlatHandler::new(backend);
    while let Some(thread) = aux_thread.as_ref() {
        if thread.is_finished() {
            if let Some(thread) = aux_thread.take() {
                let _ = thread.join();
            }
        } else if let Some(packet) = server.poll(None) {
            let _ = server.dispatch(packet, &mut handler);
        }
    }
    server.run(&mut handler)
}

fn hardware_backend(
    args: &raven_rt::Args,
) -> Result<(PiPlatform, Option<raven_rt::thread::Thread>, Option<Vchiq>), Errno> {
    // `devd` passes the driver name as argv[0]; the capability plan starts at argv[1].
    let base = args
        .iter()
        .find_map(|s| s.strip_prefix("vchiq="))
        .map(|s| s.parse::<u32>().map_err(|_| Errno::EINVAL))
        .transpose()?;
    let args: Vec<&str> = args
        .iter()
        .skip(1)
        .filter(|s| !s.starts_with("vchiq="))
        .collect();
    let resources = resources::parse(&args).map_err(|error| {
        console_println!("platd: resource plan: {error}");
        Errno::EINVAL
    })?;
    let offset = resources.mailbox_offset;
    let length = resources.mailbox.len;
    let total = offset.checked_add(length).ok_or(Errno::EINVAL)?;
    let page = raven_rt::map_mmio_mut(Handle(resources.mailbox.handle), page_len(total)?)?;
    let (prefix, property) = page.split_at_mut(offset);
    let mailbox =
        raven_driver::MmioRegion::with_offset(property, 0, length).map_err(|_| Errno::EINVAL)?;
    let link = base.map(|first| Vchiq::new(first, prefix)).transpose()?;
    let gpio = map_mmio(resources.gpio.handle, resources.gpio.len)?;
    if let (Ok(one), Ok(three)) = (gpio.read_u32(4), gpio.read_u32(12)) {
        let (console, aux, sdio) = raven_platd::pi4_pin_state(one, three);
        console_println!("platd: pinmux PL011={console} AUX={aux} SDIO={sdio}");
        if resources.sdio_pins || resources.aux_pins {
            console_println!("platd: initial GPFSEL3={three:#010x}");
        }
    }
    let buffer = map_dma(resources.dma.handle, resources.dma.len)?;
    let mut platform = PiPlatform::new(
        mailbox,
        buffer,
        Handle(resources.dma.handle),
        gpio,
        resources.shutdown,
    );
    if resources.sdio_pins {
        platform.prepare_radio(true);
    }
    if resources.aux_pins {
        platform.prepare_radio(false);
    }
    let thread = resources.aux.and_then(|grant| {
        let mut start = || {
            let aux = OwnedAux::from_grants(grant)?;
            let hz = platform.radio_clock(false)?;
            let shutdown = resources.shutdown.ok_or(Errno::ENODEV)?;
            *AUX.lock() = Some((aux, platform.mailbox.clone(), shutdown));
            raven_rt::thread::spawn(identify_aux, hz as usize, 512 * 1024).inspect_err(|_| {
                drop(AUX.lock().take());
            })
        };
        match start() {
            Ok(thread) => Some(thread),
            Err(error) => {
                console_println!("platd: AUX deferred: {}", error.description());
                None
            }
        }
    });
    Ok((platform, thread, link))
}

fn identify_aux(hz: usize) {
    let Some((mut aux, mut mailbox, shutdown)) = AUX.lock().take() else {
        return;
    };
    match aux.identify(hz as u32, 6_000) {
        Ok(identity) => {
            let (manufacturer, hci, lmp) = identity.version;
            console_println!("platd: BT manufacturer={manufacturer:#x} HCI={hci:#x} LMP={lmp:#x}");
            match identity.patch {
                Some(file) => {
                    console_println!("platd: BT Local Name verified: {file}; patch deferred")
                }
                None => console_println!("platd: BT no patch matches version and Local Name"),
            }
            #[cfg(feature = "bluetooth-service")]
            if identity.patch.is_some() {
                aux.run_radio(&mut mailbox, shutdown, hz as u32);
            }
            *AUX.lock() = Some((aux, mailbox, shutdown));
        }
        Err(error) => console_println!("platd: AUX identification deferred: {error:?}"),
    }
}

fn page_len(length: usize) -> Result<usize, Errno> {
    length
        .checked_add(raven_driver::PAGE - 1)
        .map(|value| value & !(raven_driver::PAGE - 1))
        .filter(|value| *value != 0)
        .ok_or(Errno::EINVAL)
}

pub(super) fn map_mmio(handle: u32, length: usize) -> Result<raven_driver::MmioRegion, Errno> {
    let window = raven_rt::map_mmio_mut(Handle(handle), page_len(length)?)?;
    raven_driver::MmioRegion::with_offset(window, 0, length).map_err(|_| Errno::EINVAL)
}

static DOORBELLS: SpinLock<Option<Vchiq>> = SpinLock::new(None);

fn forward_doorbells(_: usize) {
    let Some(link) = DOORBELLS.lock().take() else {
        return;
    };
    if let Err(error) = link.forward() {
        console_println!("platd: VCHIQ forwarding stopped: {}", error.description());
    }
}

struct Vchiq {
    bells: raven_driver::MmioRegion,
    slots: raven_platd::vchiq::Slots,
    irq: Handle,
    rx: Handle,
    tx: Handle,
    init: Handle,
}

impl Vchiq {
    fn new(base: u32, prefix: &'static mut [u8]) -> Result<Self, Errno> {
        if prefix.len() != 0x880 || !(6..=8).contains(&base) {
            return Err(Errno::EINVAL);
        }
        let info = raven_rt::dma_info(Handle(base))?;
        Ok(Self {
            bells: raven_driver::MmioRegion::with_offset(prefix, 0x840, 12)
                .map_err(|_| Errno::EINVAL)?,
            slots: raven_platd::vchiq::Slots::new(info.bus_addr, info.len, info.flags)?,
            irq: Handle(base + 1),
            rx: Handle(base + 2),
            tx: Handle(base + 3),
            init: Handle(base + 4),
        })
    }

    fn run(
        mut self,
        platform: PiPlatform,
        mut aux: Option<raven_rt::thread::Thread>,
    ) -> Result<(), Errno> {
        use raven_rt::event::{EventQueue, EvqEvent, READABLE, SIGNALED};
        let mut server = Server::register("plat")?;
        let mut handler = PlatHandler::new(platform);
        let queue = EventQueue::create()?;
        queue.add(server.provider_handle(), READABLE, 1)?;
        queue.add(self.init, SIGNALED, 4)?;
        console_println!("platd: ready backend=hardware VCHIQ");
        loop {
            if aux.as_ref().is_some_and(|t| t.is_finished())
                && let Some(t) = aux.take()
            {
                let _ = t.join();
            }
            // RECV can block. Service one level notification at a time,
            // and stop multiplexing scheme traffic as soon as slots are published.
            let mut events = [EvqEvent::default(); 1];
            let count = queue.wait(&mut events, 0)?;
            for event in &events[..count] {
                match event.cookie {
                    1 => {
                        if let Some(packet) = server.poll(Some(core::time::Duration::ZERO)) {
                            let _ = server.dispatch(packet, &mut handler);
                        }
                    }
                    4 => {
                        let word = self.slots.take_word().ok_or(Errno::EINVAL)?;
                        queue.delete(self.init)?;
                        queue.delete(server.provider_handle())?;
                        let _ = raven_rt::handle_close(queue.handle());
                        *DOORBELLS.lock() = Some(self);
                        let forwarder = raven_rt::thread::spawn(forward_doorbells, 0, 32768);
                        match forwarder {
                            Ok(_worker) => {
                                if let Err(err) = handler.backend.publish_vchiq(word) {
                                    console_println!("platd: VCHIQ mailbox: {}", err.description());
                                } else {
                                    console_println!("platd: VCHIQ slots published");
                                }
                                server.run(&mut handler)
                            }
                            Err(err) => {
                                console_println!("platd: VCHIQ worker: {}", err.description());
                                server.run(&mut handler)
                            }
                        }
                    }
                    _ => return Err(Errno::EINVAL),
                }
            }
        }
    }

    fn forward(mut self) -> Result<(), Errno> {
        use raven_rt::event::{EventQueue, EvqEvent, SIGNALED, event_signal};
        let queue = EventQueue::create()?;
        queue.add(self.irq, SIGNALED, 2)?;
        queue.add(self.tx, SIGNALED, 3)?;
        raven_rt::sys::irq_ack(self.irq)?;
        loop {
            let mut events = [EvqEvent::default(); 2];
            let count = queue.wait(&mut events, 0)?;
            for event in &events[..count] {
                match event.cookie {
                    2 => {
                        if raven_rt::sys::irq_wait(self.irq, 1)? == 0 {
                            continue;
                        }
                        // DOORBELL0 is read-to-clear. Complete the read before unmasking.
                        let status = self.bells.read_u32(0).map_err(|_| Errno::EIO)?;
                        self.bells.complete();
                        raven_rt::sys::irq_ack(self.irq)?;
                        if status & 4 != 0 {
                            event_signal(self.rx, 1)?;
                        }
                    }
                    3 => {
                        self.bells.complete();
                        self.bells.write_u32(8, 0).map_err(|_| Errno::EIO)?;
                        self.bells.complete();
                    }
                    _ => return Err(Errno::EINVAL),
                }
            }
        }
    }
}

fn map_dma(handle: u32, length: usize) -> Result<raven_driver::DmaRegion, Errno> {
    let info = raven_rt::dma_info(Handle(handle))?;
    let window = raven_rt::map_mmio_mut(Handle(handle), page_len(length)?)?;
    Ok(raven_driver::DmaRegion::new(window, info.bus_addr))
}
