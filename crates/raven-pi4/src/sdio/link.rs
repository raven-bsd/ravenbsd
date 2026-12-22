// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Matched card and BCM2835 SDHCI timing on the exclusive SDIO bus.

use super::{Card, CommandHost, Error, cis_transfer_hz, pio};
use crate::registers::{
    CLOCK_DIVIDER_HIGH_SHIFT, CLOCK_DIVIDER_LOW_SHIFT, CLOCK_INTERNAL_ENABLE,
    CLOCK_INTERNAL_STABLE, CLOCK_SD_ENABLE, HOST_CONTROL_4BIT, HOST_CONTROL_HIGH_SPEED,
    PRESENT_CMD_INHIBIT, PRESENT_DAT_INHIBIT, Register,
};
use crate::{BusWidth, Capabilities, ClockPlan, EncodedCommand, SpecVersion, SpeedMode};

// NetBSD sdmmc_ioreg.h: CCCR bus interface, card capability and speed.
const CCCR_WIDTH: u32 = 0x07;
const CCCR_CAPS: u32 = 0x08;
const CCCR_SPEED: u32 = 0x13;
const WIDTH_MASK: u8 = 0x03;
const WIDTH_FOUR_BIT: u8 = 2;
const LOW_SPEED: u8 = 1 << 6;
const LOW_SPEED_FOUR_BIT: u8 = 1 << 7;
const SUPPORTS_HIGH_SPEED: u8 = 1;
const ENABLE_HIGH_SPEED: u8 = 1 << 1;
const SPEED_MASK: u8 = 0x0e;

const HOST_MODE: u32 = (HOST_CONTROL_4BIT | HOST_CONTROL_HIGH_SPEED) as u32 | (1 << 5);
const DIVIDER: u32 = (0xff << CLOCK_DIVIDER_LOW_SHIFT) | (3 << CLOCK_DIVIDER_HIGH_SHIFT);
const CLOCK_MODE: u32 = DIVIDER | (1 << 5); // Includes programmable-clock selection.
const RUNNING: u32 = (CLOCK_INTERNAL_ENABLE | CLOCK_INTERNAL_STABLE | CLOCK_SD_ENABLE) as u32;
const SD_ENABLE: u32 = CLOCK_SD_ENABLE as u32;
const CLOCK_ENABLES: u32 = (CLOCK_INTERNAL_ENABLE | CLOCK_SD_ENABLE) as u32;
const STABLE: u32 = CLOCK_INTERNAL_STABLE as u32;
const CLOCK_WRITABLE: u32 = 0x00ff_ffff & !STABLE; // No software-reset bits or stability status.

/// Negotiated SDIO timing. The clock is the rounded-down actual host rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusTiming {
    /// Number of data lines enabled at both endpoints.
    pub width: BusWidth,
    /// Actual card clock, after applying the controller divider.
    pub clock_hz: u32,
    /// Both endpoints selected high-speed timing.
    pub high_speed: bool,
}

/// PIO transport on an SDHCI host prepared by `initialize_host`.
pub struct Sdhci<'a> {
    io: &'a mut dyn FnMut(usize, Option<u32>) -> Result<u32, Error>,
    check: &'a mut dyn FnMut() -> Result<(), Error>,
    delay_us: &'a mut dyn FnMut(u32) -> Result<(), Error>,
    base_hz: u32,
    last_command: u8,
}

#[derive(Clone, Copy)]
struct HostTiming {
    mode: u32,
    clock: u32,
}

impl<'a> Sdhci<'a> {
    /// Use the same verified base clock and exclusive register window as
    /// identification. Both callbacks must honor the caller's deadline.
    pub fn new(
        base_hz: u32,
        io: &'a mut dyn FnMut(usize, Option<u32>) -> Result<u32, Error>,
        check: &'a mut dyn FnMut() -> Result<(), Error>,
        delay_us: &'a mut dyn FnMut(u32) -> Result<(), Error>,
    ) -> Self {
        Self {
            io,
            check,
            delay_us,
            base_hz,
            last_command: 0,
        }
    }

    /// Last command that reached the host operation.
    pub fn last_command(&self) -> u8 {
        self.last_command
    }

    /// Identify and select the card at the host's identification timing.
    pub fn select_card(&mut self, attempts: u16) -> Result<Card<'_, Self>, Error> {
        Card::probe_host(self, attempts)
    }

    fn read(&mut self, reg: Register) -> Result<u32, Error> {
        (self.check)()?;
        (self.io)(reg.offset(), None)
    }

    fn write(&mut self, reg: Register, value: u32) -> Result<(), Error> {
        (self.check)()?;
        (self.io)(reg.offset(), Some(value))?;
        Ok(())
    }

    /// Enable or disable SDHCI card interrupt status and signal bits without
    /// disturbing PIO completion or error status enables or other sources.
    pub fn set_card_interrupt(&mut self, enable: bool) -> Result<(), Error> {
        const CARD_INTERRUPT: u32 = 1 << 8;
        let status = self.read(Register::NormalInterruptStatusEnable)?;
        let signal = self.read(Register::NormalInterruptSignalEnable)?;
        let status = if enable {
            status | CARD_INTERRUPT
        } else {
            status & !CARD_INTERRUPT
        };
        let signal = if enable {
            signal | CARD_INTERRUPT
        } else {
            signal & !CARD_INTERRUPT
        };
        self.write(Register::NormalInterruptStatusEnable, status)?;
        self.write(Register::NormalInterruptSignalEnable, signal)?;
        let actual_status = self.read(Register::NormalInterruptStatusEnable)?;
        let actual_signal = self.read(Register::NormalInterruptSignalEnable)?;
        if actual_status & CARD_INTERRUPT != status & CARD_INTERRUPT
            || actual_signal & CARD_INTERRUPT != signal & CARD_INTERRUPT
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    fn apply(&mut self, timing: HostTiming) -> Result<(), Error> {
        use Register::*;
        let inhibit = PRESENT_CMD_INHIBIT | PRESENT_DAT_INHIBIT;
        while self.read(PresentState)? & inhibit != 0 {}
        let current = self.read(ClockControl)?;
        self.write(ClockControl, current & CLOCK_WRITABLE & !CLOCK_ENABLES)?;
        if self.read(ClockControl)? & CLOCK_ENABLES != 0 {
            return Err(Error::Protocol);
        }
        let host = self.read(HostControl)?;
        self.write(HostControl, (host & !HOST_MODE) | timing.mode)?;
        if self.read(HostControl)? & HOST_MODE != timing.mode {
            return Err(Error::Protocol);
        }
        let stopped = timing.clock & !SD_ENABLE;
        self.write(ClockControl, stopped)?;
        // NetBSD sdhc_bus_clock_ddr gives the internal clock 10 ms to
        // stabilize (1000 polls, 10 us apart). Retain the outer deadline.
        for _ in 0..1000 {
            if self.read(ClockControl)? & STABLE != 0 {
                self.write(ClockControl, timing.clock)?;
                let expected = timing.clock & CLOCK_WRITABLE | STABLE;
                let actual = self.read(ClockControl)? & (CLOCK_WRITABLE | STABLE);
                return if actual == expected {
                    Ok(())
                } else {
                    Err(Error::Protocol)
                };
            }
            (self.delay_us)(10)?;
        }
        Err(Error::Timeout)
    }
}

impl CommandHost for Sdhci<'_> {
    fn issue(&mut self, command: EncodedCommand, data: &mut [u8]) -> Result<u32, Error> {
        (self.check)()?;
        self.last_command = (command.command >> 8) as u8;
        let response = pio(&mut self.io, command, data, &mut self.check)?;
        // NetBSD sdmmc_io_send_op_cond: pace only a pending CMD5 after
        // the voltage query, never the initial query itself.
        if self.last_command == 5 && command.argument != 0 && response & (1 << 31) == 0 {
            (self.delay_us)(10_000)?;
            (self.check)()?;
        }
        Ok(response)
    }

    fn set_card_interrupt(&mut self, enable: bool) -> Result<(), Error> {
        Sdhci::set_card_interrupt(self, enable)
    }
}

impl Card<'_, Sdhci<'_>> {
    /// Negotiate the bus before programming any function. The owner
    /// supplies the verified wiring width and optional board clock cap.
    /// On failure, verify identification timing on both endpoints or
    /// retire the card. Only the SDIO host's registers are accessed.
    pub fn negotiate_bus(
        &mut self,
        wired_width: BusWidth,
        max_hz: Option<u32>,
    ) -> Result<BusTiming, Error> {
        if self.retired {
            return Err(Error::RecoveryRequired);
        }
        if self.configured.iter().any(Option::is_some) {
            return Err(Error::Range);
        }

        let version = (self.host.read(Register::SlotInterruptStatus)? >> 16) as u16;
        let spec = SpecVersion::from_register(version as u8);
        let base = self.host.base_hz;
        let plan =
            |hz| ClockPlan::for_frequency(base, hz, spec).map_err(|_| Error::Clock(base, version));
        let identification = plan(SpeedMode::Identification.frequency_hz())?;
        let host_caps = Capabilities::from_raw(self.host.read(Register::Capabilities)?);
        let original_mode = self.host.read(Register::HostControl)? & HOST_MODE;
        let original_clock = self.host.read(Register::ClockControl)?;
        let original_width = self.direct(0, CCCR_WIDTH, None)?;
        let original_speed = self.direct(0, CCCR_SPEED, None)?;
        if original_mode != 0
            || original_clock & (CLOCK_MODE | RUNNING)
                != (u32::from(identification.control) | RUNNING)
            || original_width & WIDTH_MASK != 0
            || original_speed & SPEED_MASK != 0
        {
            return self.retire();
        }

        let caps = self.direct(0, CCCR_CAPS, None)?;
        let width = if wired_width == BusWidth::Bit4
            && (caps & LOW_SPEED == 0 || caps & LOW_SPEED_FOUR_BIT != 0)
        {
            BusWidth::Bit4
        } else {
            BusWidth::Bit1
        };
        // CISTPL_FUNCE, type 0 (common), is the default speed ceiling.
        let tuple = self.common_tuple(0x22, 4)?;
        if self.direct(0, tuple, None)? != 0 {
            return Err(Error::Protocol);
        }
        let default_limit = SpeedMode::Default.frequency_hz();
        let cap = max_hz.unwrap_or(SpeedMode::HighSpeed.frequency_hz());
        let default = plan(
            cis_transfer_hz(self.direct(0, tuple + 3, None)?)?
                .min(default_limit)
                .min(cap),
        )?;
        let high = if original_speed & SUPPORTS_HIGH_SPEED != 0
            && host_caps.high_speed_supported()
            && cap > default_limit
        {
            Some(plan(cap.min(SpeedMode::HighSpeed.frequency_hz()))?)
        } else {
            None
        };
        let high = high.filter(|p| p.actual_hz > default_limit);
        let faster = high.is_some();
        let chosen = high.unwrap_or(default);
        let new_width = original_width
            | if width == BusWidth::Bit4 {
                WIDTH_FOUR_BIT
            } else {
                0
            };
        let new_speed = original_speed | if faster { ENABLE_HIGH_SPEED } else { 0 };
        let original = HostTiming {
            mode: original_mode,
            clock: original_clock & CLOCK_WRITABLE,
        };
        let mode = width.host_control_bits() | if faster { HOST_CONTROL_HIGH_SPEED } else { 0 };
        let negotiated = HostTiming {
            mode: u32::from(mode),
            clock: (original.clock & !CLOCK_MODE) | u32::from(chosen.control),
        };

        let result = (|| {
            if new_width != original_width {
                self.write_card_mode(CCCR_WIDTH, WIDTH_MASK, new_width)?;
            }
            if new_speed != original_speed {
                self.write_card_mode(CCCR_SPEED, SPEED_MASK, new_speed)?;
                // NetBSD waits at least eight identification clocks
                // after selecting high speed, before raising SDCLK.
                (self.host.delay_us)(8_000_000u32.div_ceil(identification.actual_hz))?;
            }
            self.host.apply(negotiated)?;
            self.verify_card_mode(CCCR_WIDTH, WIDTH_MASK, new_width)?;
            self.verify_card_mode(CCCR_SPEED, SPEED_MASK, new_speed)
        })();
        if let Err(error) = result {
            // Restore the slow host first. CMD52 runs on CMD, independent
            // of DAT width; it can undo even an unacknowledged CCCR write.
            if self.host.apply(original).is_err()
                || self
                    .restore_card_mode(CCCR_SPEED, SPEED_MASK, original_speed)
                    .is_err()
                || self
                    .restore_card_mode(CCCR_WIDTH, WIDTH_MASK, original_width)
                    .is_err()
            {
                return self.retire();
            }
            return Err(error);
        }
        Ok(BusTiming {
            width,
            clock_hz: chosen.actual_hz,
            high_speed: faster,
        })
    }

    fn write_card_mode(&mut self, reg: u32, mask: u8, value: u8) -> Result<(), Error> {
        self.direct(0, reg, Some(value))?;
        self.verify_card_mode(reg, mask, value)
    }

    fn verify_card_mode(&mut self, reg: u32, mask: u8, value: u8) -> Result<(), Error> {
        if self.direct(0, reg, None)? & mask != value & mask {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    fn restore_card_mode(&mut self, reg: u32, mask: u8, value: u8) -> Result<(), Error> {
        let current = self.direct(0, reg, None)?;
        if current & mask != value & mask {
            self.write_card_mode(reg, mask, (current & !mask) | (value & mask))?;
        }
        Ok(())
    }
}
