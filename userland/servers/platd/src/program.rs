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
use crate::hardware::PiPlatform;

entry!(main);

// Keep the successful probe's exclusive pair with the mailbox owner.
// The identification thread never holds the mailbox while waiting for HCI.
static AUX: SpinLock<Option<OwnedAux>> = SpinLock::new(None);

fn main(args: raven_rt::Args) -> i32 {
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
            Ok((platform, thread)) => (Box::new(platform), thread),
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
    let channel = args
        .iter()
        .find_map(|s| s.strip_prefix("audio-channel=")?.parse::<u8>().ok())
        .filter(|c| !fake && *c < 7);
    let mut handler = PlatHandler::new(backend, channel);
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
) -> Result<(PiPlatform, Option<raven_rt::thread::Thread>), Errno> {
    // `devd` passes the driver name as argv[0]; the capability plan starts at argv[1].
    let audio = args.iter().any(|arg| arg.starts_with("audio-channel="));
    let args: Vec<&str> = args
        .iter()
        .skip(1)
        .filter(|s| !s.starts_with("audio-channel="))
        .collect();
    let resources = resources::parse(&args).map_err(|error| {
        console_println!("platd: resource plan: {error}");
        Errno::EINVAL
    })?;
    let mailbox = map_mmio_offset(
        resources.mailbox.handle,
        resources.mailbox.len,
        resources.mailbox_offset,
    )?;
    let gpio = map_mmio(
        resources.gpio.handle,
        if audio {
            resources.gpio.len.max(0xf0)
        } else {
            resources.gpio.len
        },
    )?;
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
            *AUX.lock() = Some(aux);
            raven_rt::thread::spawn(identify_aux, hz as usize, 32 * 1024).inspect_err(|_| {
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
    Ok((platform, thread))
}

fn identify_aux(hz: usize) {
    let Some(mut aux) = AUX.lock().take() else {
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
            *AUX.lock() = Some(aux);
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

fn map_mmio_offset(
    handle: u32,
    length: usize,
    offset: usize,
) -> Result<raven_driver::MmioRegion, Errno> {
    let total = offset.checked_add(length).ok_or(Errno::EINVAL)?;
    let window = raven_rt::map_mmio_mut(Handle(handle), page_len(total)?)?;
    raven_driver::MmioRegion::with_offset(window, offset, length).map_err(|_| Errno::EINVAL)
}

fn map_dma(handle: u32, length: usize) -> Result<raven_driver::DmaRegion, Errno> {
    let info = raven_rt::dma_info(Handle(handle))?;
    let window = raven_rt::map_mmio_mut(Handle(handle), page_len(length)?)?;
    Ok(raven_driver::DmaRegion::new(window, info.bus_addr))
}
