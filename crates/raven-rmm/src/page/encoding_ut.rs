// SPDX-License-Identifier: MIT
// Copyright (c) 2017 Jeremy Soller
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host regressions for the AArch64 descriptor scope contract.

use super::*;
use crate::PhysAddr;
use crate::arch::aarch64::NG;

#[test]
fn supervisor_only_ttbr0_leaf_is_non_global() {
    // The kernel's PROT_NONE leaf is present but lacks the EL0 USER bit. It still belongs to
    // one TTBR0 address space, so its descriptor must be ASID-scoped (nG set), not global.
    let flags = PageFlags::from_bits(crate::page::PRESENT | crate::page::NO_EXECUTE);
    let descriptor = Aarch64Encoding::leaf(PhysAddr(0x1234_5000), flags, PageSize::Size4K);
    assert_eq!(
        descriptor & NG,
        NG,
        "a present supervisor-only TTBR0 leaf must carry nG"
    );
    let (_address, decoded, _size) = Aarch64Encoding::decode(descriptor, 0);
    assert!(decoded.is_present());
    assert!(!decoded.is_user());
    assert!(
        !decoded.is_global(),
        "decoded PROT_NONE TTBR0 leaf must not be global"
    );
}

#[test]
fn ttbr0_scope_follows_global_flag_not_el0_permission() {
    for flags in [
        PageFlags::user_rw(),
        PageFlags::user_ro(),
        PageFlags::user_rx(),
        PageFlags::from_bits(crate::page::PRESENT | crate::page::NO_EXECUTE),
    ] {
        let descriptor = Aarch64Encoding::leaf(PhysAddr(0x2000_0000), flags, PageSize::Size4K);
        assert_eq!(
            descriptor & NG,
            NG,
            "non-global TTBR0 flags must encode nG: {flags:?}"
        );
    }
    for flags in [
        PageFlags::kernel_rw(),
        PageFlags::kernel_ro(),
        PageFlags::kernel_rx(),
        PageFlags::kernel_device(),
    ] {
        let descriptor = Aarch64Encoding::leaf(PhysAddr(0x4000_0000), flags, PageSize::Size4K);
        assert_eq!(
            descriptor & NG,
            0,
            "global TTBR1/kernel flags must clear nG: {flags:?}"
        );
    }
}
