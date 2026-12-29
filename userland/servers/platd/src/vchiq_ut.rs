// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;
#[test]
fn publication_is_fixed_and_single_use() {
    let mut slots = Slots::new(0xfff8_0000, 524288, DMA_INFO_WINDOW).unwrap();
    assert_eq!(slots.take_word(), Some(0xfff8_0003));
    assert_eq!(slots.take_word(), None);
}
#[test]
fn require_uncached_aligned_window() {
    for bus in [0, 0xbfff_f000, 0xc000_0010, 0xfff8_1000, u64::MAX] {
        assert!(Slots::new(bus, 524288, DMA_INFO_WINDOW).is_err());
    }
    assert!(Slots::new(0xc000_0000, 4096, DMA_INFO_WINDOW).is_err());
    assert!(
        Slots::new(
            0xc000_0000,
            524288,
            DMA_INFO_WINDOW | raven_abi::syscall::DMA_INFO_SYNC_REQUIRED
        )
        .is_err()
    );
}
