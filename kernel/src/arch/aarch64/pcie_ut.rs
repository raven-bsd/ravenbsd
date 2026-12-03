// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the BCM2711 PCIe config-window seam.
//!
//! Oracle: FreeBSD `sys/arm/broadcom/bcm2835/bcm2838_pci.c`
//! `bcm_pcib_is_valid_quad` / `bcm_get_offset_and_prepare_config`; NetBSD
//! `sys/arch/arm/broadcom/bcm2838_pcie.c` `bcmstb_conf_read` / `bcmstb_conf_write` and
//! `sys/arch/arm/broadcom/bcm2838_pcie.h`.

use super::*;
use raven_pci::config::NO_DEVICE;
use raven_pci::{Bdf, ConfigSpace};

/// Words needed to reach the indirect index register at `0x9000`.
const REGISTER_WORDS: usize = 0x9004 / 4;

fn window(registers: &mut [u32; REGISTER_WORDS]) -> MmioWindow {
    let length = core::mem::size_of_val(registers);
    // SAFETY: the array is 4-byte aligned and live for the test, and `length` is its exact
    // byte length, so the device-window invariant of `MmioWindow::new` holds.
    unsafe { MmioWindow::new(registers.as_mut_ptr().cast::<u8>(), length) }
        .expect("aligned register window")
}

fn bdf(bus: u8, device: u8, function: u8) -> Bdf {
    Bdf::new(bus, device, function).expect("valid bdf")
}

#[test]
fn config_rejects_bus_zero_targets_other_than_the_root_port() {
    // Donor `bcm_pcib_is_valid_quad`: probing any slot or function other than 0:0.0 on bus 0
    // locks the BCM2711 memory controller, so the cycle must never reach the controller.
    let mut registers = [0u32; REGISTER_WORDS];
    let mut config = IndirectConfig::new(window(&mut registers));

    assert_eq!(config.read32(bdf(0, 1, 0), 0x00), NO_DEVICE);
    assert_eq!(
        registers[0x9000 / 4],
        0,
        "a rejected read must not program the indirect index register"
    );

    config.write32(bdf(0, 0, 1), 0x10, 0x1234_5678);
    assert_eq!(
        registers[0x9000 / 4],
        0,
        "a rejected write must not program the indirect index register"
    );
    assert_eq!(
        registers[0x10 / 4],
        0,
        "a rejected write must not reach the direct root window"
    );
}
