// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the sub-page MMIO window arithmetic.

use super::*;

/// The aarch64 QEMU `virt` transport discovered by S85i-VIRTIO (`virtio-mmio-bus.31`).
const VIRTIO_MMIO_31: u64 = 0x0a00_3e00;

fn window(base: u64, len: u64) -> (u64, u64) {
    let window = mmio_window(base, len).expect("valid window");
    (window.base, window.len)
}

#[test]
fn an_aligned_window_keeps_its_base_and_length() {
    assert_eq!(window(0x0a00_0000, 0x1000), (0x0a00_0000, 0x1000));
    assert_eq!(window(0x0901_0000, 0x2000), (0x0901_0000, 0x2000));
}

#[test]
fn the_discovered_transport_rounds_down_to_its_containing_page() {
    // QEMU puts the default virtio-net transport at 0x0a003e00; the containing page starts at
    // 0x0a003000 and the 0x1000-byte request ends at 0x0a004e00, which needs a second page.
    assert_eq!(window(VIRTIO_MMIO_31, 0x1000), (0x0a00_3000, 0x2000));
}

#[test]
fn offset_and_length_fit_inside_the_containing_page() {
    // The 0x200-byte virtio-mmio register window at 0x...e00 ends inside its own page.
    assert_eq!(window(VIRTIO_MMIO_31, 0x200), (0x0a00_3000, 0x1000));
}

#[test]
fn offset_and_length_exactly_fill_the_last_page() {
    assert_eq!(window(0x0a00_0e00, 0x200), (0x0a00_0000, 0x1000));
    assert_eq!(window(0x0a00_0e00, 0x201), (0x0a00_0000, 0x2000));
}

#[test]
fn a_zero_length_is_refused() {
    assert_eq!(mmio_window(0x0a00_3e00, 0), None);
}

#[test]
fn an_unrepresentable_length_is_refused() {
    assert_eq!(mmio_window(0x0a00_0000, u64::MAX), None);
    assert_eq!(mmio_window(0x0a00_0e00, u64::MAX), None);
}

#[test]
fn a_page_rounded_end_past_the_address_space_is_refused() {
    // 0xffff_ffff_ffff_f000 + 0x1000 has no representable exclusive end, and the same page
    // rounded from 0xffff_ffff_ffff_fe00 has the same end.
    assert_eq!(mmio_window(0xffff_ffff_ffff_f000, 0x1000), None);
    assert_eq!(mmio_window(0xffff_ffff_ffff_fe00, 0x200), None);
}
