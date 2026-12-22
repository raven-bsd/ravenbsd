// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `platd` startup: select the fake or hardware backend and serve `plat:`.

use alloc::boxed::Box;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_plat::{FakePlatform, Platform};
use raven_platd::resources;
use raven_rt::console_println;
use raven_rt::entry;
use raven_scheme::Server;

use crate::handler::PlatHandler;
use crate::hardware::PiPlatform;

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    if let Some(mode @ ("sdio-probe" | "aux-probe")) = args.get(1) {
        let Some(board) = args.get(2) else {
            return 1;
        };
        return match crate::probe::run(mode == "sdio-probe", board) {
            Ok(()) => 0,
            Err(error) => {
                console_println!("platd: {mode} deferred: {}", error.description());
                1
            }
        };
    }
    let fake = args
        .iter()
        .any(|argument| argument == "fake" || argument.starts_with("fake="));
    let backend: Box<dyn Platform> = if fake {
        Box::new(FakePlatform::new())
    } else {
        match hardware_backend(&args) {
            Ok(platform) => Box::new(platform),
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
    server.run(&mut handler);
}

fn hardware_backend(args: &raven_rt::Args) -> Result<PiPlatform, Errno> {
    // `devd` passes the driver name as argv[0]; the capability plan starts at argv[1].
    let args: Vec<&str> = args.iter().skip(1).collect();
    let resources = resources::parse(&args).map_err(|error| {
        console_println!("platd: resource plan: {error}");
        Errno::EINVAL
    })?;
    let mailbox = map_mmio_offset(
        resources.mailbox.handle,
        resources.mailbox.len,
        resources.mailbox_offset,
    )?;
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
    Ok(platform)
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
