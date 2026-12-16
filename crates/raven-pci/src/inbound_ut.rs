// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Assertions for BCM2711 inbound `dma-ranges` decoding and BAR2 programming.

use super::{InboundWindow, decode_dma_ranges, encode_ibar_size};

#[test]
fn scb_size_controls_the_viewport_without_widening_the_dma_limit() {
    let window = decode_dma_ranges(&LIVE_4G_CELLS, 3, 2, 2).unwrap();
    let program = window.program_with_scb_sizes(&[0x2_0000_0000]).unwrap();
    assert_eq!(program.window_size, 0x2_0000_0000);
    assert_eq!(program.size_code, 18);
    assert_eq!(program.bar_config_hi, 4);
    assert_eq!(window.size, 0xc000_0000);
    assert!(window.program_with_scb_sizes(&[0x8000_0000]).is_none());
    assert!(window.program_with_scb_sizes(&[0xc000_0000]).is_none());
}

// The live Pi 4 4 GiB firmware DTB patches dma-ranges to:
//   <0x02000000 0x4 0x00000000 0x0 0x00000000 0x0 0xc0000000>
const LIVE_4G_CELLS: [u64; 7] = [
    0x0200_0000,
    0x0000_0004,
    0x0000_0000,
    0x0000_0000,
    0x0000_0000,
    0x0000_0000,
    0xc000_0000,
];

// The unpatched firmware DTB static image has the same size with PCI base 0.
const STATIC_CELLS: [u64; 7] = [
    0x0200_0000,
    0x0000_0000,
    0x0000_0000,
    0x0000_0000,
    0x0000_0000,
    0x0000_0000,
    0xc000_0000,
];

#[test]
fn live_pi4_four_gigabyte_dma_ranges_decodes_to_the_firmware_window() {
    let window = decode_dma_ranges(&LIVE_4G_CELLS, 3, 2, 2).expect("live dma-ranges");
    assert_eq!(
        window,
        InboundWindow {
            pci_base: 0x4_0000_0000,
            cpu_base: 0,
            size: 0xc000_0000,
        }
    );
    let program = window.program().expect("inbound program");
    assert_eq!(program.window_size, 0x1_0000_0000);
    assert_eq!(program.size_code, 17);
    assert_eq!(
        program.bar_config_lo, 17,
        "PCI base 16 GiB has zero low word"
    );
    assert_eq!(program.bar_config_hi, 4, "PCI base high word is 4");
}

#[test]
fn static_zero_based_dma_ranges_programs_bar2_at_zero() {
    let window = decode_dma_ranges(&STATIC_CELLS, 3, 2, 2).expect("static dma-ranges");
    let program = window.program().expect("inbound program");
    assert_eq!(program.pci_base, 0);
    assert_eq!(program.size_code, 17);
    assert_eq!(program.bar_config_lo, 17);
    assert_eq!(program.bar_config_hi, 0);
}

#[test]
fn a_two_gigabyte_window_uses_the_lower_size_code() {
    let cells = [0x0200_0000u64, 0, 0, 0, 0, 0, 0x8000_0000];
    let window = decode_dma_ranges(&cells, 3, 2, 2).expect("2 GiB dma-ranges");
    let program = window.program().expect("inbound program");
    assert_eq!(program.window_size, 0x8000_0000);
    assert_eq!(program.size_code, 16);
    assert_eq!(program.bar_config_lo, 16);
    assert_eq!(program.bar_config_hi, 0);
}

#[test]
fn inbound_program_rejects_a_nonzero_cpu_base_or_unaligned_pci_base() {
    assert!(
        InboundWindow {
            pci_base: 0,
            cpu_base: 0x1000,
            size: 0x8000_0000,
        }
        .program()
        .is_none()
    );
    assert!(
        InboundWindow {
            pci_base: 0x2000_0000,
            cpu_base: 0,
            size: 0xc000_0000,
        }
        .program()
        .is_none()
    );
}

#[test]
fn ibar_size_encoding_matches_the_bcm2711_ranges() {
    assert_eq!(encode_ibar_size(0x1000), Some(0x1c));
    assert_eq!(encode_ibar_size(0x8000), Some(0x1f));
    assert_eq!(encode_ibar_size(0x1_0000), Some(1));
    assert_eq!(encode_ibar_size(0x1_0000_0000), Some(17));
    assert_eq!(encode_ibar_size(0x2_0000_0000), Some(18));
    assert_eq!(encode_ibar_size(0x3000), None);
}
