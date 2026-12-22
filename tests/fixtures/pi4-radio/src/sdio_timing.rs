// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! SDHCI register model for the coupled SDIO timing transition.

use core::cell::Cell;
use raven_pi4::Register::*;
use raven_pi4::{
    BusWidth, Register,
    sdio::{BusTiming, Error, Sdhci, initialize_host},
};

const BASE_HZ: u32 = 100_000_000;
const INITIAL_DIVIDER: u32 = 0x7d00; // SDHCI 3.00: 100 MHz / (2 * 125).

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    Clean,
    CardCompletion,
    ClockLock,
    Restore,
    CardDataRejected,
}

struct Controller {
    registers: [u32; 64],
    interface: u8,
    speed: u8,
    caps: u8,
    cis_rate: u8,
    ioex: u8,
    fault: Fault,
}

impl Controller {
    fn new(host_hs: bool, card_hs: bool, caps: u8, cis_rate: u8, fault: Fault) -> Self {
        let mut registers = [0; 64];
        registers[SlotInterruptStatus.offset() / 4] = 2 << 16;
        registers[Capabilities.offset() / 4] = u32::from(host_hs) << 21;
        registers[HostControl.offset() / 4] = 0x0f00; // Unrelated power-control bits.
        Self {
            registers,
            interface: 0x80, // Unrelated card-detect disable bit.
            speed: u8::from(card_hs),
            caps,
            cis_rate,
            ioex: 0,
            fault,
        }
    }

    fn read(&self, reg: Register) -> u32 {
        self.registers[reg.offset() / 4]
    }

    fn write(&mut self, reg: Register, value: u32) {
        self.registers[reg.offset() / 4] = value;
    }

    fn access(&mut self, offset: usize, value: Option<u32>) -> Result<u32, Error> {
        let Some(value) = value else {
            return Ok(self.registers[offset / 4]);
        };
        match offset {
            n if n == ClockControl.offset() => {
                let old = self.read(ClockControl);
                let divider = value & 0xffc0;
                let stable = value & 1 != 0
                    && (divider == INITIAL_DIVIDER
                        || !matches!(self.fault, Fault::ClockLock | Fault::Restore));
                if value & 4 != 0 {
                    assert_eq!(divider, old & 0xffc0);
                    assert!(stable);
                }
                self.write(ClockControl, value & 0xfffffd | (u32::from(stable) << 1));
            }
            n if n == HostControl.offset() => {
                assert_eq!(self.read(ClockControl) & 5, 0);
                assert_eq!(value & !6, 0x0f00);
                self.write(HostControl, value);
            }
            n if n == NormalInterruptStatus.offset() => {
                assert_eq!(value & (1 << 8), 0, "SDIO IRQ must not be cleared by PIO");
                self.write(
                    NormalInterruptStatus,
                    self.read(NormalInterruptStatus) & !value,
                );
            }
            n if n == TransferMode.offset() => self.command(value >> 24)?,
            n if n == Argument.offset()
                || n == BlockSize.offset()
                || n == NormalInterruptStatusEnable.offset() =>
            {
                self.registers[offset / 4] = value;
            }
            n if n == NormalInterruptSignalEnable.offset() => {
                assert_eq!(value, 0, "timing transition must not arm IRQs");
            }
            _ => panic!("unexpected SDHCI write {offset:#x}"),
        }
        Ok(0)
    }

    fn command(&mut self, index: u32) -> Result<(), Error> {
        let arg = self.read(Argument);
        assert_eq!(self.read(ClockControl) & 7, 7);
        let mut status = 1;
        let response = match index {
            5 => 0xa0ff8000,
            3 => 1 << 16,
            7 => {
                status |= 2;
                0
            }
            52 => {
                let reg = (arg >> 9) & 0x1ffff;
                if arg >> 31 != 0 {
                    match reg {
                        2 => self.ioex = arg as u8,
                        7 => self.interface = arg as u8,
                        0x13 => {
                            let new = arg as u8;
                            if self.fault == Fault::Restore && new & 2 == 0 {
                                return Err(Error::Timeout);
                            }
                            self.speed = new;
                            if self.fault == Fault::CardCompletion && new & 2 != 0 {
                                return Err(Error::Timeout);
                            }
                        }
                        0x110 | 0x111 => {}
                        _ => panic!("unexpected CMD52 write {reg:#x}"),
                    }
                }
                match reg {
                    2 | 3 => u32::from(self.ioex),
                    7 => u32::from(self.interface),
                    8 => u32::from(self.caps),
                    9 => 0x40,
                    10 | 11 | 0x110 | 0x111 => 0,
                    0x13 => u32::from(self.speed),
                    0x40..=0x4c => {
                        let cis = [
                            0x20,
                            4,
                            0xd0,
                            2,
                            0xa6,
                            0xa9,
                            0x22,
                            4,
                            0,
                            0,
                            2,
                            self.cis_rate,
                            0xff,
                        ];
                        u32::from(cis[(reg - 0x40) as usize])
                    }
                    _ => panic!("unexpected CMD52 read {reg:#x}"),
                }
            }
            53 => {
                assert_eq!(self.read(HostControl) & 2 != 0, self.interface & 3 == 2);
                assert_eq!(self.read(HostControl) & 4 != 0, self.speed & 2 != 0);
                assert_eq!(self.ioex & 2, 2);
                assert_eq!(self.read(BlockSize), 0x10004);
                if self.fault == Fault::CardDataRejected {
                    self.fault = Fault::Clean;
                    1 << 9 // R5 FUNCTION_NUMBER, so there is no buffer-ready event.
                } else {
                    self.write(DataPort, 0x4241_4443);
                    status |= 2 | 32;
                    0
                }
            }
            _ => panic!("unexpected command CMD{index}"),
        };
        self.write(Response0, response);
        self.write(NormalInterruptStatus, status | (1 << 8));
        Ok(())
    }
}

fn exercise(
    mut model: Controller,
    wired: BusWidth,
    cap: Option<u32>,
    expected: Result<BusTiming, Error>,
) {
    let original = (model.interface, model.speed);
    let reject_data = model.fault == Fault::CardDataRejected;
    let mut io = |reg, val| model.access(reg, val);
    assert_eq!(initialize_host(&mut io, BASE_HZ, || Ok(())), Ok(400_000));
    let elapsed = Cell::new(0);
    let checks = Cell::new(0);
    let check = &mut || {
        checks.set(checks.get() + 1);
        if elapsed.get() < 100_000 && checks.get() < 100_000 {
            Ok(())
        } else {
            Err(Error::Timeout)
        }
    };
    let delay = &mut |us| {
        elapsed.set(elapsed.get() + us);
        Ok(())
    };
    let mut host = Sdhci::new(BASE_HZ, &mut io, check, delay);
    let mut card = host.select_card(2).unwrap();
    assert_eq!(card.negotiate_bus(wired, cap), expected);
    if expected == Err(Error::RecoveryRequired) {
        assert_eq!(card.direct(0, 7, None), Err(Error::RecoveryRequired));
    } else {
        // An actual PIO data command exercises the matched mode, including
        // the restored identification mode in recoverable failure cases.
        card.enable(1, 64, 1).unwrap();
        let mut data = [0; 4];
        if reject_data {
            assert_eq!(
                card.transfer(1, 0, true, false, &mut data),
                Err(Error::Protocol)
            );
            assert_eq!(data, [0; 4]);
        }
        card.transfer(1, 0, true, false, &mut data).unwrap();
        assert_eq!(data, [0x43, 0x44, 0x41, 0x42]);
    }
    if let Ok(timing) = expected {
        let divisor = (model.read(ClockControl) >> 8) & 0xff;
        assert_eq!(BASE_HZ / (divisor.max(1) * 2), timing.clock_hz);
        assert_eq!(elapsed.get() >= 20, timing.high_speed);
    } else {
        assert_eq!(model.read(ClockControl) & 0xffc7, INITIAL_DIVIDER | 7);
        assert_eq!(model.read(HostControl), 0x0f00);
        if expected != Err(Error::RecoveryRequired) {
            assert_eq!((model.interface, model.speed), original);
        }
    }
}

pub fn verify() {
    use BusWidth::{Bit1, Bit4};
    use Fault::*;
    exercise(
        Controller::new(true, true, 0, 0x32, CardDataRejected),
        Bit4,
        None,
        Ok(BusTiming {
            width: Bit4,
            clock_hz: 50_000_000,
            high_speed: true,
        }),
    );
    raven_rt::console_println!("pi4-radio: SDMMC CMD53 rejection before data passed");
    exercise(
        Controller::new(true, true, 0, 0x32, Clean),
        Bit1,
        Some(20_000_000),
        Ok(BusTiming {
            width: Bit1,
            clock_hz: 16_666_666,
            high_speed: false,
        }),
    );
    exercise(
        Controller::new(false, true, 0x40, 0x48, Clean),
        Bit4,
        None,
        Ok(BusTiming {
            width: Bit1,
            clock_hz: 400_000,
            high_speed: false,
        }),
    );
    exercise(
        Controller::new(true, false, 0xc0, 0x48, Clean),
        Bit4,
        None,
        Ok(BusTiming {
            width: Bit4,
            clock_hz: 400_000,
            high_speed: false,
        }),
    );
    raven_rt::console_println!("pi4-radio: SDMMC width and clock negotiated");
    for (fault, error) in [
        (CardCompletion, Error::Timeout),
        (ClockLock, Error::Timeout),
        (Restore, Error::RecoveryRequired),
    ] {
        exercise(
            Controller::new(true, true, 0, 0x32, fault),
            Bit4,
            None,
            Err(error),
        );
    }
    raven_rt::console_println!("pi4-radio: SDMMC timing rollback and retirement passed");
}
