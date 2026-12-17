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

#[test]
fn the_identity_domain_reports_unprotected() {
    assert_eq!(DMA_DOMAIN_IDENTITY.isolation, DmaIsolation::None);
    assert_eq!(
        DMA_DOMAIN_IDENTITY.isolation.info_flag(),
        DMA_INFO_UNPROTECTED
    );
}

#[test]
fn a_synthetic_dma_ranges_window_reports_window() {
    // The cells are the synthetic dma-ranges entry the aarch64 window proof boots with:
    // dma-ranges = <0xc0000000 0x0 0x0 0x80000000> under a two-cell parent.
    let domain = window_domain(0xc000_0000, 0x0, 0x8000_0000);
    assert_eq!(domain.isolation, DmaIsolation::Window);
    assert_eq!(domain.isolation.info_flag(), DMA_INFO_WINDOW);
    assert_eq!(domain.range.diagnostic_offset(), 0xc000_0000);
    assert_eq!(domain.range.diagnostic_end(), 0x1_4000_0000);
    assert_eq!(domain.id, 0);
}

#[test]
fn an_iommu_domain_reports_isolated() {
    let domain = DmaDomain {
        isolation: DmaIsolation::Iommu,
        ..DMA_DOMAIN_IDENTITY
    };
    assert_eq!(domain.isolation.info_flag(), DMA_INFO_ISOLATED);
}

#[test]
fn every_class_reports_exactly_one_isolation_bit() {
    for isolation in [
        DmaIsolation::None,
        DmaIsolation::Window,
        DmaIsolation::Iommu,
    ] {
        let flag = isolation.info_flag();
        assert_eq!(flag & !raven_abi::syscall::DMA_INFO_ISOLATION_MASK, 0);
        assert_eq!(flag.count_ones(), 1);
    }
}

#[test]
fn require_isolated_accepts_only_an_iommu_domain() {
    assert_eq!(require_isolated(DmaIsolation::Iommu), Ok(()));
    assert_eq!(require_isolated(DmaIsolation::Window), Err(Errno::ENOTSUP));
    assert_eq!(require_isolated(DmaIsolation::None), Err(Errno::ENOTSUP));
}
