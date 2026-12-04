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

#[test]
fn config_accepts_the_root_port_and_bus_one() {
    let mut registers = [0u32; REGISTER_WORDS];
    registers[0] = 0x14E4_2711;
    registers[0x8000 / 4] = 0x1106_3483;
    let mut config = IndirectConfig::new(window(&mut registers));

    assert_eq!(config.read32(bdf(0, 0, 0), 0x00), 0x14E4_2711);
    assert_eq!(config.read32(bdf(1, 0, 0), 0x00), 0x1106_3483);
    assert_eq!(
        registers[0x9000 / 4],
        1 << 20,
        "the VL805 window is selected with bus 1 in the index register"
    );
}

#[test]
fn config_rejects_offsets_past_the_last_config_word() {
    let mut registers = [0u32; REGISTER_WORDS];
    registers[0x8000 / 4 + (0xFFC / 4)] = 0xABCD_EF01;
    let mut config = IndirectConfig::new(window(&mut registers));

    assert_eq!(config.read32(bdf(2, 0, 0), 0xFFD), NO_DEVICE);
    assert_eq!(
        registers[0x9000 / 4],
        0,
        "an out-of-range offset must not program the indirect index register"
    );
    assert_eq!(config.read32(bdf(2, 0, 0), 0xFFC), 0xABCD_EF01);
}

#[test]
fn register_offsets_match_the_donor_header() {
    assert_eq!(MISC_PCIE_STATUS, 0x4068);
    assert_eq!(STATUS_PHYLINKUP, 0x10);
    assert_eq!(STATUS_DL_ACTIVE, 0x20);
    assert_eq!(STATUS_ROOT_COMPLEX, 0x80);
    assert_eq!(LINK_POLL_LIMIT, 100);
    assert_eq!(BUS_WINDOW_LOW, 0x400C);
    assert_eq!(BUS_WINDOW_HIGH, 0x4010);
    assert_eq!(CPU_WINDOW_LOW, 0x4070);
    assert_eq!(CPU_WINDOW_START_HIGH, 0x4080);
    assert_eq!(CPU_WINDOW_END_HIGH, 0x4084);
    assert_eq!(CONFIG_OFFSET_MAX, 0xFFC);
}

#[test]
fn link_ready_needs_the_phy_and_data_link_bits() {
    assert!(!link_ready(0));
    assert!(!link_ready(STATUS_PHYLINKUP));
    assert!(!link_ready(STATUS_DL_ACTIVE));
    assert!(link_ready(STATUS_PHYLINKUP | STATUS_DL_ACTIVE));
    assert!(link_ready(u32::MAX));
    assert!(!root_complex(STATUS_PHYLINKUP | STATUS_DL_ACTIVE));
    assert!(root_complex(
        STATUS_PHYLINKUP | STATUS_DL_ACTIVE | STATUS_ROOT_COMPLEX
    ));
}

#[test]
fn inbound_size_codes_match_the_donor_field_encoding() {
    assert_eq!(inbound_size(11), None);
    assert_eq!(inbound_size(12), Some(28));
    assert_eq!(inbound_size(15), Some(31));
    assert_eq!(inbound_size(16), Some(1));
    assert_eq!(inbound_size(32), Some(17));
    assert_eq!(inbound_size(35), Some(20));
    assert_eq!(inbound_size(36), None);
}

#[test]
fn memory_window_matches_the_pi4_dtb_range() {
    // Pi 4 firmware tree: PCI 0xc0000000, CPU 0x6_0000_0000, 1 GiB.
    assert_eq!(
        memory_window(0xC000_0000, 0x6_0000_0000, 0x4000_0000),
        Some(MemoryWindow {
            bus_low: 0xC000_0000,
            bus_high: 0,
            cpu_low: 0x3FF0_0000,
            cpu_start_high: 6,
            cpu_end_high: 6,
        })
    );
}

#[test]
fn memory_window_end_high_covers_the_last_byte() {
    // A window ending across a 4 GiB boundary: the donor end-high field is the end address,
    // not the start address (NetBSD bcmstb_setwin writes `base` there; FreeBSD is the oracle).
    assert_eq!(
        memory_window(0x1_0000_0000, 0xFFFF_0000, 0x2_0000),
        Some(MemoryWindow {
            bus_low: 0,
            bus_high: 1,
            cpu_low: 0xFFF0,
            cpu_start_high: 0,
            cpu_end_high: 1,
        })
    );
}

#[test]
fn memory_window_rejects_empty_and_overflowing_windows() {
    assert_eq!(memory_window(0, 0, 0), None);
    assert_eq!(memory_window(0, u64::MAX, 2), None);
}
