// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Diskless raspi4b only. Use SDHCI force-event registers, never issue a card command.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]

use raven_abi::{
    errno::Errno,
    syscall::{IRQ_PI4_EMMC2, IRQ_PI4_SDIO},
    types::Handle,
};
use raven_driver::MmioRegion;
use raven_rt::{entry, println, sys::*};
use raven_scheme::{Ctx, Handler, HandlerResult, Opened, Server};

entry!(main);

const ERROR: u32 = 1 << 16;

fn main(args: raven_rt::Args) -> i32 {
    if args.iter().any(|a| a == "test-clocks") {
        return disk_worker();
    }
    if let Err(e) = exercise() {
        println!("mmc-irq: failed {e:?}");
        return 1;
    }
    println!("mmc-irq: passed");
    0
}

// Supply the SDIO readiness reply that QEMU's firmware GPIO expander
// cannot produce, and service real EMMC2 interrupts on request.
struct Disk {
    emmc: MmioRegion,
    irq: Handle,
    sdio_seen: bool,
    owner_done: bool,
}
impl Handler for Disk {
    fn open(&mut self, path: &str, _: u32, _: u32, _: &Ctx) -> HandlerResult<Opened> {
        match path {
            "radio/sdio" => Ok(Opened::File(1)),
            "disk/check" | "disk/done" => {
                let result = self.exercise_irq();
                if let Err(error) = result {
                    return Err(error.into());
                }
                if path == "disk/done" {
                    Ok(Opened::File(3))
                } else {
                    Ok(Opened::File(2))
                }
            }
            _ => Err(Errno::ENOENT.into()),
        }
    }
    fn read(&mut self, file: u64, _: u64, buf: &mut [u8]) -> HandlerResult<usize> {
        assert_eq!(file, 1);
        let hz: u32 = 100_000_000;
        buf[..4].copy_from_slice(&hz.to_le_bytes());
        Ok(4)
    }
    fn close(&mut self, file: u64) -> HandlerResult<()> {
        self.sdio_seen |= file == 1;
        self.owner_done |= file == 3;
        Ok(())
    }
}

impl Disk {
    fn exercise_irq(&mut self) -> Result<(), Errno> {
        irq_ack(self.irq)?;
        for offset in [0x34, 0x38, 0x50] {
            self.emmc.write_u32(offset, ERROR).map_err(|_| Errno::EIO)?;
        }
        assert_eq!(irq_wait(self.irq, 500_000_000)?, 1);
        self.emmc.write_u32(0x30, ERROR).map_err(|_| Errno::EIO)?;
        irq_ack(self.irq)?;
        raven_rt::console_println!("mmc-irq: EMMC2 completion serviced");
        Ok(())
    }
}

fn disk_worker() -> i32 {
    let mut server = Server::register("plat").unwrap();
    let window = map_mmio_mut(Handle(3), 4096).unwrap();
    let mut disk = Disk {
        emmc: MmioRegion::with_offset(window, 0, 256).unwrap(),
        irq: Handle(5),
        sdio_seen: false,
        owner_done: false,
    };
    while !(disk.sdio_seen && disk.owner_done) {
        let packet = server.poll(None).unwrap();
        server.dispatch(packet, &mut disk).unwrap();
    }
    raven_rt::console_println!("mmc-irq: disk checks complete");
    0
}

fn page(base: u64) -> Result<MmioRegion, Errno> {
    let handle = mmio_create(Handle::ROOT_DEVICE, base, 4096, 0)?;
    let window = map_mmio_mut(handle, 4096)?;
    MmioRegion::with_offset(window, 0, 256).map_err(|_| Errno::EINVAL)
}

fn exercise() -> Result<(), Errno> {
    log_finish_boot()?;
    let claim = |kind| irq_create(Handle::ROOT_DEVICE, kind, 158, None);
    assert_eq!(claim(IRQ_PI4_SDIO), Err(Errno::ENODEV));
    let legacy = claim(IRQ_LEGACY)?;
    assert_eq!(claim(IRQ_PI4_EMMC2), Err(Errno::EBUSY));
    handle_close(legacy)?;
    let disk = claim(IRQ_PI4_EMMC2)?;
    let wifi = claim(IRQ_PI4_SDIO)?;
    assert_eq!(claim(IRQ_LEGACY), Err(Errno::EBUSY));
    assert_eq!(claim(IRQ_PI4_SDIO), Err(Errno::EBUSY));
    println!("mmc-irq: ownership passed");
    let mut emmc = page(0xfe340000)?;
    let mut sdio = page(0xfe300000)?;
    for host in [&mut emmc, &mut sdio] {
        host.write_u32(0x34, ERROR).unwrap();
        host.write_u32(0x38, ERROR).unwrap();
        host.write_u32(0x50, ERROR).unwrap();
    }
    irq_ack(disk)?;
    assert_eq!(irq_wait(disk, 500_000_000)?, 1);
    assert_eq!(irq_wait(wifi, 500_000_000)?, 1);
    for host in [&mut emmc, &mut sdio] {
        assert_eq!(host.read_u32(0x38).unwrap(), 0);
        assert_eq!(host.read_u32(0x30).unwrap() & ERROR, ERROR);
    }
    println!("mmc-irq: simultaneous passed");
    emmc.write_u32(0x30, ERROR).unwrap();
    emmc.write_u32(0x50, ERROR).unwrap();
    irq_ack(disk)?;
    assert_eq!(irq_wait(disk, 500_000_000)?, 1);
    handle_close(wifi)?;
    let replacement = claim(IRQ_PI4_SDIO)?;
    irq_ack(replacement)?;
    assert_eq!(sdio.read_u32(0x38).unwrap(), 0);
    assert_eq!(irq_wait(replacement, 5_000_000)?, 0);
    emmc.write_u32(0x30, ERROR).unwrap();
    irq_ack(disk)?;
    assert_eq!(emmc.read_u32(0x38).unwrap(), ERROR);
    sdio.write_u32(0x38, ERROR).unwrap();
    assert_eq!(irq_wait(replacement, 500_000_000)?, 1);
    assert_eq!(irq_wait(disk, 5_000_000)?, 0);
    handle_close(replacement)?;
    emmc.write_u32(0x50, ERROR).unwrap();
    assert_eq!(irq_wait(disk, 500_000_000)?, 1);
    emmc.write_u32(0x30, ERROR).unwrap();
    handle_close(disk)?;
    handle_close(claim(IRQ_LEGACY)?)?;
    Ok(())
}
