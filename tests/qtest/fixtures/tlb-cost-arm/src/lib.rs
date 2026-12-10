// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S958 source conformance for the measured aarch64 TLB cost path.
//!
//! The guest row (`tlb-cost-arm`) measures the real four-CPU path. These assertions pin the
//! construction that makes the measurement meaningful: the root switch must not invalidate an
//! ASID that generation ownership already protects, and a known-root shootdown must invalidate
//! that ASID rather than walk every ASID page by page.

// The crate exists only for this source-conformance test target.
#![cfg(test)]

const MMU: &str = include_str!("../../../../../kernel/src/arch/aarch64/mmu.rs");
const SMP: &str = include_str!("../../../../../kernel/src/sched/smp_shim.rs");

/// The text of the function named `name`, up to its closing brace at column zero.
fn function_body<'a>(source: &'a str, name: &str) -> &'a str {
    let marker = format!("fn {name}");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("{name} is missing from the kernel source"));
    let rest = &source[start..];
    let end = rest
        .find("\n}\n")
        .unwrap_or_else(|| panic!("{name} has no closing brace"));
    &rest[..end.saturating_add(2)]
}

#[test]
fn switch_does_not_invalidate_the_incoming_asid() {
    let body = function_body(MMU, "switch_ttbr0");
    assert!(
        !body.contains("tlbi aside1is"),
        "switch_ttbr0 must rely on generation ownership, not a per-switch ASID invalidation"
    );
    assert!(
        body.contains("msr ttbr0_el1"),
        "switch_ttbr0 must still install the leased ASID and root"
    );
}

#[test]
fn known_root_range_invalidates_the_asid() {
    let asid_body = function_body(MMU, "tlb_flush_range_asid");
    assert!(
        asid_body.contains("tlbi vae1is"),
        "the one-ASID range flush must use tlbi vae1is"
    );
    assert!(
        asid_body.contains("ASID_PAGES"),
        "the one-ASID range flush must be visible to the cost counters"
    );
    let all_body = function_body(MMU, "tlb_flush_range");
    assert!(
        all_body.contains("tlbi vaae1is"),
        "the unknown-root fallback must keep the all-ASID walk"
    );
}

#[test]
fn large_ranges_use_the_bulk_invalidation() {
    let asid_body = function_body(MMU, "tlb_flush_range_asid");
    assert!(
        asid_body.contains("MAX_INVAL_PAGES") && asid_body.contains("tlb_flush_asid(asid)"),
        "a large known-root range must use one ASID-wide invalidation"
    );
    let all_body = function_body(MMU, "tlb_flush_range");
    assert!(
        all_body.contains("MAX_INVAL_PAGES") && all_body.contains("tlb_flush_all()"),
        "a large unknown-root range must use one full invalidation"
    );
}

#[test]
fn shootdown_selects_the_asid_for_the_running_root() {
    let body = function_body(SMP, "flush_range_for_root");
    assert!(
        body.contains("tlb_flush_range_asid"),
        "flush_range_for_root must use the one-ASID range invalidation"
    );
    assert!(
        body.contains("current_asid(me)"),
        "the shooter must derive the ASID from the root it is running"
    );
}
