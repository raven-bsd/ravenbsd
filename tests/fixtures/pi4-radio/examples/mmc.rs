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

// Supply the two readiness replies that QEMU's firmware GPIO expander
// cannot produce. This mock is available only in the diskless test initfs.
struct Clocks(u8);
impl Handler for Clocks {
    fn open(&mut self, path: &str, _: u32, _: u32, _: &Ctx) -> HandlerResult<Opened> {
        match path {
            "radio/sdio" => Ok(Opened::File(1)),
            "radio/aux" => Ok(Opened::File(2)),
            _ => Err(Errno::ENOENT.into()),
        }
    }
    fn read(&mut self, file: u64, _: u64, buf: &mut [u8]) -> HandlerResult<usize> {
        let hz: u32 = if file == 1 { 100_000_000 } else { 250_000_000 };
        buf[..4].copy_from_slice(&hz.to_le_bytes());
        Ok(4)
    }
    fn close(&mut self, file: u64) -> HandlerResult<()> {
        self.0 |= file as u8;
        Ok(())
    }
}

fn disk_worker() -> i32 {
    let mut server = Server::register("plat").unwrap();
    let mut clocks = Clocks(0);
    while clocks.0 != 3 {
        let packet = server.poll(None).unwrap();
        server.dispatch(packet, &mut clocks).unwrap();
    }
    // Test the transferred IRQ after the probe processes have exited.
    nanosleep(2_000_000_000).unwrap();
    let window = map_mmio_mut(Handle(3), 4096).unwrap();
    let mut emmc = MmioRegion::with_offset(window, 0, 256).unwrap();
    let irq = Handle(5);
    irq_ack(irq).unwrap();
    emmc.write_u32(0x34, ERROR).unwrap();
    emmc.write_u32(0x38, ERROR).unwrap();
    emmc.write_u32(0x50, ERROR).unwrap();
    assert_eq!(irq_wait(irq, 500_000_000), Ok(1));
    emmc.write_u32(0x30, ERROR).unwrap();
    irq_ack(irq).unwrap();
    raven_rt::console_println!("mmc-irq: disk survived radio exit");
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
