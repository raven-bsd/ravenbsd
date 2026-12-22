// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Pi 4 B radio pin groups.

use raven_plat::gpio::{Function, Pull};

/// Apply one verified pin group before serving any GPIO clients. As in NetBSD
/// bcm2835_gpio.c, BCM2711 uses GPPUPPDN (up=1) before selecting the function.
/// GPIO 30/33 are CTS/RX; GPIO 35..39 are CMD/DAT. Leave RTS/TX and CLK unbiased.
///
/// # Errors
/// Refuse console or mux conflicts before writing. Restore changed words on a
/// failed write or readback. The caller must defer that worker on any error.
pub fn configure(
    sdio: bool,
    mut io: impl FnMut(usize, Option<u32>) -> Option<u32>,
) -> Result<(), &'static str> {
    const FSEL3: usize = 0x0c;
    const PULL1: usize = 0xe8;
    const PULL2: usize = 0xec;
    let one = io(4, None).ok_or("GPFSEL1 read")?;
    let three = io(FSEL3, None).ok_or("GPFSEL3 read")?;
    if !crate::pi4_pin_state(one, three).0 {
        return Err("PL011 mux");
    }
    let (pins, function) = if sdio {
        (34..40, Function::Alt3)
    } else {
        (30..34, Function::Alt5)
    };
    let mut mux = three;
    let mut pulls = [0; 2];
    let mut masks = [0; 2];
    for pin in pins {
        let shift = 3 * (pin - 30);
        let old = (three >> shift) & 7;
        if old != Function::Input.bits() && old != function.bits() {
            return Err("pin busy");
        }
        mux |= function.bits() << shift;
        let index = usize::from(pin >= 32);
        let shift = 2 * (pin % 16);
        masks[index] |= 3 << shift;
        if matches!(pin, 30 | 33 | 35..=39) {
            pulls[index] |= Pull::Up.bits() << shift;
        }
    }
    let mut changes = [(PULL1, 0, 0), (PULL2, 0, 0), (FSEL3, three, mux)];
    for i in 0..2 {
        if masks[i] != 0 {
            let old = io(changes[i].0, None).ok_or("pull read")?;
            changes[i].1 = old;
            changes[i].2 = (old & !masks[i]) | pulls[i];
        }
    }
    for (i, &(offset, old, new)) in changes.iter().enumerate() {
        if old == new {
            continue;
        }
        if io(offset, Some(new)).is_none() || io(offset, None) != Some(new) {
            let mut restored = true;
            for &(reg, before, after) in changes[..=i].iter().rev() {
                if before != after {
                    restored &= io(reg, Some(before)).is_some() && io(reg, None) == Some(before);
                }
            }
            return Err(if restored { "readback" } else { "rollback" });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONSOLE: u32 = (4 << 12) | (4 << 15);
    const AUX: u32 = 0x492;
    const SDIO: u32 = 0x3ffff000;

    #[test]
    fn input_pins_take_the_reviewed_functions_and_pulls() {
        for sdio in [false, true] {
            let mut regs = [0; 60];
            regs[1] = CONSOLE;
            regs[3] = 0xc0000000;
            regs[58] = 0x0abcdef0;
            regs[59] = 0x98760000;
            let mut writes = alloc::vec::Vec::new();
            for _ in 0..2 {
                configure(sdio, |offset, value| {
                    if let Some(word) = value {
                        writes.push(offset);
                        regs[offset / 4] = word;
                    }
                    Some(regs[offset / 4])
                })
                .unwrap();
            }
            assert_eq!(regs[1], CONSOLE);
            assert_eq!(regs[3], 0xc0000000 | if sdio { SDIO } else { AUX });
            assert_eq!(regs[58], if sdio { 0x0abcdef0 } else { 0x1abcdef0 });
            assert_eq!(regs[59], if sdio { 0x98765540 } else { 0x98760004 });
            assert_eq!(
                writes,
                if sdio {
                    alloc::vec![0xec, 12]
                } else {
                    alloc::vec![0xe8, 0xec, 12]
                }
            );
        }
    }

    #[test]
    fn unrelated_mux_fields_survive_and_conflicts_stay_untouched() {
        for sdio in [false, true] {
            let other = if sdio { AUX } else { SDIO };
            for (console, mux) in [
                (0, other),
                (CONSOLE, other | if sdio { 1 << 12 } else { 1 }),
            ] {
                assert!(
                    configure(sdio, |offset, value| {
                        assert_eq!(value, None);
                        Some(match offset {
                            4 => console,
                            12 => mux,
                            _ => 0,
                        })
                    })
                    .is_err()
                );
            }
            let mut regs = [0; 60];
            regs[1] = CONSOLE;
            regs[3] = other;
            configure(sdio, |offset, value| {
                if let Some(word) = value {
                    regs[offset / 4] = word;
                }
                Some(regs[offset / 4])
            })
            .unwrap();
            assert_eq!(crate::pi4_pin_state(regs[1], regs[3]), (true, true, true));
        }
    }

    #[test]
    fn failed_readback_restores_the_original_registers() {
        for stuck in [0xe8, 0xec, 12] {
            let mut regs = [0; 60];
            regs[1] = CONSOLE;
            regs[3] = SDIO;
            regs[59] = 0x5540;
            let before = regs;
            assert!(
                configure(false, |offset, value| {
                    if let Some(word) = value
                        && offset != stuck
                    {
                        regs[offset / 4] = word;
                    }
                    Some(regs[offset / 4])
                })
                .is_err()
            );
            assert_eq!(regs, before);
        }
    }
}
