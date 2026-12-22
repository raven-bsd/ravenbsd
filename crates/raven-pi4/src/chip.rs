// SPDX-License-Identifier: ISC
// Copyright (c) 2010-2016 Broadcom Corporation
// Copyright (c) 2016,2017 Patrick Wildt <patrick@blueri.se>
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//! NetBSD bwfm_chip_dmp_erom_scan and bwfm_chip_tcm_ramsize, with fallible
//! reads, a finite enumeration table and distinct SDIO/CR4/D11 mappings.
use crate::sdio::{CHIPCOMMON_BASE as CHIPCOMMON, Error};

const WRAPPERS: u32 = 0x1810_0000;
// BCMA EROM register map: remap control follows the enumeration table
// (FreeBSD sys/dev/bhnd/bcma/bcma_eromreg.h).
const REMAP_CONTROL: u32 = 0xe00;
pub(crate) const MAX_TCM: u32 = 0xc0000;

#[derive(Default, Copy, Clone)]
pub(crate) struct Core {
    pub base: u32,
    pub wrapper: u32,
}

pub(crate) struct Cores {
    pub cpu: Core,
    pub sdio: Core,
    pub d11: Core,
}

pub(crate) fn discover(
    expected: (u32, u8),
    mut read: impl FnMut(u32) -> Result<u32, Error>,
) -> Result<Cores, Error> {
    let id = read(CHIPCOMMON)?;
    if id >> 28 != 1 || (id & 0xffff, ((id >> 16) & 15) as u8) != expected {
        return Err(Error::Unsupported);
    }
    let rom = read(CHIPCOMMON + 0xfc)?;
    if !(CHIPCOMMON + 0x1000..WRAPPERS).contains(&rom) || rom & 0xfff != 0 {
        return Err(Error::Protocol);
    }
    let mut next = (0..REMAP_CONTROL)
        .step_by(4)
        .map(|offset| read(rom + offset));
    let mut word = || next.next().ok_or(Error::Protocol)?;
    let mut cores = [Core::default(); 4];
    let mut seen = [false; 4];
    let mut current = None;
    let mut master = false;
    loop {
        let desc = word()?;
        match desc & 15 {
            15 if desc == 15 => break,
            0 if desc == 0 => continue,
            1 => {
                let info = word()?;
                if info & 15 != 1 {
                    return Err(Error::Protocol);
                }
                current = [0x800, 0x812, 0x829, 0x83e]
                    .iter()
                    .position(|&n| n == (desc >> 8) & 0xfff);
                master = false;
                if let Some(i) = current {
                    if seen[i] || info & 0x00ff_c000 == 0 {
                        return Err(Error::Protocol);
                    }
                    seen[i] = true;
                }
            }
            3 => master = true,
            5 | 13 => {
                let wide = desc & 8 != 0 && word()? != 0;
                if desc & 0x30 == 0x30 {
                    if word()? & 8 != 0 {
                        word()?;
                    }
                    continue;
                }
                let Some(i) = current else { continue };
                if wide || desc & 0x30 != 0 {
                    continue;
                }
                let core = &mut cores[i];
                let addr = desc & !0xfff;
                let kind = (desc >> 6) & 3;
                if kind == 0 && core.base == 0 {
                    core.base = addr;
                } else if kind == (if master { 3 } else { 2 }) && core.wrapper == 0 {
                    core.wrapper = addr;
                }
            }
            _ => return Err(Error::Protocol),
        }
    }
    for (i, c) in cores.iter().enumerate() {
        if !(CHIPCOMMON..WRAPPERS).contains(&c.base)
            || c.base == rom
            || c.wrapper & 0xfff0_0000 != WRAPPERS
            || cores[..i]
                .iter()
                .any(|other| other.base == c.base || other.wrapper == c.wrapper)
        {
            return Err(Error::Protocol);
        }
    }
    let [common, d11, sdio, cpu] = cores;
    if common.base != CHIPCOMMON {
        return Err(Error::Protocol);
    }
    Ok(Cores { cpu, sdio, d11 })
}

impl Core {
    fn check_halted(
        self,
        reg: &mut impl FnMut(u32, Option<u32>) -> Result<u32, Error>,
    ) -> Result<(), Error> {
        // bwfm_chip_ai_isup plus CR4 CPUHALT.
        if reg(self.wrapper + 0x408, None)? & 0x23 != 0x21
            || reg(self.wrapper + 0x800, None)? & 1 != 0
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    // NetBSD bwfm_chip_ai_disable/reset. Keep the donor delays in us and
    // poll limits, propagating transport and reset failures to the owner.
    pub fn reset(
        self,
        before: u32,
        after: u32,
        mut reg: impl FnMut(u32, Option<u32>) -> Result<u32, Error>,
        mut delay: impl FnMut(u32) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let ctl = self.wrapper + 0x408;
        let reset = self.wrapper + 0x800;
        const CLK: u32 = 1;
        const FGC: u32 = 2;
        if reg(reset, None)? & 1 == 0 {
            reg(ctl, Some(before | FGC | CLK))?;
            reg(ctl, None)?;
            reg(reset, Some(1))?;
            delay(20)?;
            let mut left = 300;
            while reg(reset, None)? != 1 {
                left -= 1;
                if left == 0 {
                    return Err(Error::Timeout);
                }
            }
        }
        reg(ctl, Some(after | FGC | CLK))?;
        reg(ctl, None)?;
        for _ in 0..50 {
            if reg(reset, None)? & 1 == 0 {
                reg(ctl, Some(after | CLK))?;
                if reg(ctl, None)? & (after | CLK | FGC) != after | CLK {
                    return Err(Error::Protocol);
                }
                return Ok(());
            }
            reg(reset, Some(0))?;
            delay(60)?;
        }
        Err(Error::Timeout)
    }

    pub fn tcm(
        self,
        mut reg: impl FnMut(u32, Option<u32>) -> Result<u32, Error>,
    ) -> Result<u32, Error> {
        self.check_halted(&mut reg)?;
        let cap = reg(self.base + 4, None)?;
        let banks = (cap & 15) + ((cap >> 4) & 15);
        if banks == 0 {
            return Err(Error::Range);
        }
        let mut size = 0;
        for i in 0..banks {
            reg(self.base + 0x40, Some(i))?;
            size += ((reg(self.base + 0x44, None)? & 63) + 1) * 8192;
            if size > MAX_TCM {
                return Err(Error::Range);
            }
        }
        Ok(size)
    }
}

impl Cores {
    // NetBSD bwfm_sdio_buscore_activate and bwfm_chip_cr4_set_active.
    pub fn activate(
        &self,
        vector: u32,
        mut reg: impl FnMut(u32, Option<u32>) -> Result<u32, Error>,
        delay: impl FnMut(u32) -> Result<(), Error>,
    ) -> Result<(), Error> {
        const SDIOD_INTSTATUS: u32 = 0x20;
        const HALT: u32 = 0x20;
        self.cpu.check_halted(&mut reg)?;
        if vector == 0 {
            return Err(Error::Firmware);
        }
        reg(self.sdio.base + SDIOD_INTSTATUS, Some(u32::MAX))?;
        reg(0, Some(vector))?;
        if reg(0, None)? != vector {
            return Err(Error::Firmware);
        }
        self.cpu.reset(HALT, 0, reg, delay)
    }

    pub fn passive(
        &self,
        mut reg: impl FnMut(u32, Option<u32>) -> Result<u32, Error>,
        mut delay: impl FnMut(u32) -> Result<(), Error>,
    ) -> Result<u32, Error> {
        const HALT: u32 = 0x20;
        const PHY_CLOCK: u32 = 4;
        const PHY_RESET: u32 = 8;
        let prior = reg(self.cpu.wrapper + 0x408, None)?;
        self.cpu.reset(prior & HALT, HALT, &mut reg, &mut delay)?;
        self.d11
            .reset(PHY_CLOCK | PHY_RESET, PHY_CLOCK, &mut reg, delay)?;
        self.cpu.tcm(reg)
    }
}
