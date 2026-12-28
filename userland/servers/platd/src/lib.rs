// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-testable parts of `platd`.
//!
//! The server itself is a `no_std` program; the capability argument parser lives here so
//! `cargo nextest run -p raven-platd` can validate it on the host.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(test)]
#[path = "audio_ut.rs"]
mod audio_ut;
#[cfg(target_os = "none")]
pub mod aux;
pub mod pins;
pub mod recovery;
pub mod resources;

/// The PWM clock and granted channel share a lifetime with the jack pin pair.
pub fn claim_audio(
    pins: &mut raven_plat::GpioArbiter,
    owner: u64,
) -> Result<(), raven_abi::errno::Errno> {
    pins.claim(40, owner)?;
    if let Err(error) = pins.claim(41, owner) {
        let _ = pins.release(40, owner);
        return Err(error);
    }
    Ok(())
}
#[cfg(target_os = "none")]
pub mod sdio_probe;

#[cfg(test)]
#[path = "recovery_ut.rs"]
mod recovery_ut;

/// Pi 4 B console, Bluetooth and SDIO are dedicated board functions. Opening
/// a generic GPIO handle must never reset these pins to inputs.
pub fn pi4_reserved(pin: u8) -> bool {
    matches!(pin, 14 | 15 | 30..=39)
}

/// Read-only check of the actual PL011, AUX UART and SDIO pin functions.
pub fn pi4_pin_state(gpfsel1: u32, gpfsel3: u32) -> (bool, bool, bool) {
    use raven_plat::gpio::Function;
    let matches = |word: u32, range: core::ops::Range<u32>, function: Function| {
        range
            .into_iter()
            .all(|index| (word >> (3 * index)) & 7 == function.bits())
    };
    (
        matches(gpfsel1, 4..6, Function::Alt0),
        matches(gpfsel3, 0..4, Function::Alt5),
        matches(gpfsel3, 4..10, Function::Alt3),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_reserves_console_and_radio_pins_before_open() {
        let console = (4 << 12) | (4 << 15);
        let radios = 0x492 | (0x3ffff << 12);
        assert_eq!(pi4_pin_state(console, radios), (true, true, true));
        for pin in 0..58 {
            assert_eq!(pi4_reserved(pin), matches!(pin, 14 | 15 | 30..=39));
            let (one, three) = match pin {
                14 | 15 => (console ^ (1 << ((pin - 10) * 3)), radios),
                30..=39 => (console, radios ^ (1 << ((pin - 30) * 3))),
                _ => continue,
            };
            assert_eq!(
                pi4_pin_state(one, three),
                (pin > 15, !(30..=33).contains(&pin), pin < 34)
            );
        }
    }
}
