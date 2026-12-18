// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use alloc::vec::Vec;
use core::cell::Cell;
use raven_pi4::command::DataDirection;
use raven_pi4::fdt::DmaWindow;

const DMA_BOUNDARY: u16 = 1 << 3;
const BASE: u32 = 0xc744_c000;

struct Controller {
    normal: u16,
    enabled: u16,
    signalled: u16,
    address: u32,
    end: u32,
    resumes: Vec<u32>,
}

impl Host for Controller {
    fn read(&mut self, register: Register) -> u32 {
        match register {
            Register::NormalInterruptStatus => u32::from(self.normal & self.enabled),
            Register::ErrorInterruptStatus => 0,
            Register::DmaAddress => self.address,
            _ => 0,
        }
    }
    fn write(&mut self, register: Register, value: u32) {
        match register {
            Register::NormalInterruptStatusEnable => self.enabled = value as u16,
            Register::NormalInterruptSignalEnable => self.signalled = value as u16,
            Register::NormalInterruptStatus => self.normal &= !(value as u16),
            Register::DmaAddress => {
                assert_eq!(self.normal & DMA_BOUNDARY, 0, "clear status before resume");
                assert_eq!(value, self.address, "resume from controller progress");
                self.resumes.push(value);
                self.address = (self.address + 4096).min(self.end);
                self.normal = if self.address == self.end {
                    NORMAL_TRANSFER_COMPLETE
                } else {
                    DMA_BOUNDARY
                };
            }
            _ => {}
        }
    }
    fn now_ns(&mut self) -> u64 {
        0
    }
    fn clock_hz(&mut self) -> Option<u32> {
        None
    }
    fn dma_window(&self) -> DmaWindow {
        DmaWindow {
            bus_base: 0xc0000000,
            cpu_base: 0,
            size: 0x40000000,
        }
    }
}

fn controller() -> Controller {
    Controller {
        normal: NORMAL_CMD_COMPLETE | DMA_BOUNDARY,
        enabled: 0,
        signalled: 0,
        address: BASE + 4096,
        end: BASE + 16384,
        resumes: Vec::new(),
    }
}

#[test]
fn gpt_array_read_resumes_at_each_sdma_boundary() {
    let mut host = controller();
    enable_interrupts(&mut host);
    let mut transfer = MultiBlockTransfer::new(DataDirection::Read, 2, 512, 32).expect("transfer");
    transfer.start().expect("start");
    let mut complete = false;
    for _ in 0..5 {
        if matches!(
            poll(&mut host, &mut transfer, BASE, 16384),
            Ok(TransferEvent::Complete { bytes: 16384, .. })
        ) {
            complete = true;
            break;
        }
    }
    assert!(
        complete,
        "16 KiB GPT read stalled at the first 4 KiB DMA boundary"
    );
    assert_eq!(host.resumes, [BASE + 4096, BASE + 8192, BASE + 12288]);
    assert_ne!(host.signalled & DMA_BOUNDARY, 0);
}

#[test]
fn completed_dma_does_not_restart_at_a_simultaneous_boundary() {
    let mut host = controller();
    enable_interrupts(&mut host);
    host.normal |= NORMAL_TRANSFER_COMPLETE;
    let mut transfer = MultiBlockTransfer::new(DataDirection::Read, 2, 512, 32).unwrap();
    transfer.start().unwrap();
    assert!(matches!(
        poll(&mut host, &mut transfer, BASE, 16384),
        Ok(TransferEvent::Complete { .. })
    ));
    assert!(host.resumes.is_empty());
}

#[test]
fn dma_boundary_cannot_resume_outside_the_mapped_transfer() {
    for address in [BASE - 4096, BASE + 20480] {
        let mut host = controller();
        enable_interrupts(&mut host);
        host.address = address;
        let mut transfer = MultiBlockTransfer::new(DataDirection::Read, 2, 512, 32).unwrap();
        transfer.start().unwrap();
        assert_eq!(poll(&mut host, &mut transfer, BASE, 16384), Err(Errno::EIO));
        assert!(host.resumes.is_empty());
    }
}

#[test]
fn dma_at_the_end_waits_for_completion_without_resuming() {
    let mut host = controller();
    enable_interrupts(&mut host);
    host.address = host.end;
    let mut transfer = MultiBlockTransfer::new(DataDirection::Read, 2, 512, 32).unwrap();
    transfer.start().unwrap();
    assert_eq!(
        poll(&mut host, &mut transfer, BASE, 16384),
        Ok(TransferEvent::CommandAccepted)
    );
    assert!(host.resumes.is_empty());
    host.normal = NORMAL_TRANSFER_COMPLETE;
    assert!(matches!(
        poll(&mut host, &mut transfer, BASE, 16384),
        Ok(TransferEvent::Complete { .. })
    ));
}

#[test]
fn level_irq_is_cleared_before_rearming_on_command_and_transfer_completion() {
    struct LevelHost<'a>(&'a Cell<u16>);
    impl Host for LevelHost<'_> {
        fn read(&mut self, register: Register) -> u32 {
            if register == Register::NormalInterruptStatus {
                u32::from(self.0.get())
            } else {
                0
            }
        }
        fn write(&mut self, register: Register, value: u32) {
            if register == Register::NormalInterruptStatus {
                self.0.set(self.0.get() & !(value as u16));
            }
        }
        fn now_ns(&mut self) -> u64 {
            0
        }
        fn clock_hz(&mut self) -> Option<u32> {
            None
        }
        fn dma_window(&self) -> DmaWindow {
            controller().dma_window()
        }
    }
    let status = Cell::new(0);
    let waits = Cell::new(0);
    let rearms = Cell::new(0);
    let mut host = LevelHost(&status);
    let mut transfer = MultiBlockTransfer::new(DataDirection::Write, 2, 512, 2).unwrap();
    transfer.start().unwrap();
    wait_complete(
        &mut host,
        &mut transfer,
        BASE,
        1024,
        || {
            status.set(if waits.get() == 0 {
                NORMAL_CMD_COMPLETE
            } else {
                NORMAL_TRANSFER_COMPLETE
            });
            waits.set(waits.get() + 1);
            Ok(1)
        },
        || {
            assert_eq!(status.get(), 0, "rearmed a still-asserted interrupt");
            rearms.set(rearms.get() + 1);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!((waits.get(), rearms.get()), (2, 2));
}
