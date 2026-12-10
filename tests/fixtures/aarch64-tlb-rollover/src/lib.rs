// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S932 source conformance for the aarch64 ASID switch/rollover interlock.
//!
//! The guest proof (`aarch64-tlb-rollover`) exercises the real path under four CPUs, but a
//! losing race is timing-dependent: the kernel is allowed to be correct by construction instead
//! of by a lucky schedule. These assertions pin that construction: the active-ASID snapshot and
//! the publication of the new lease are inside the same `ASIDS` critical section, and the TTBR0
//! switch installs that published lease.

const MMU: &str = include_str!("../../../../kernel/src/arch/aarch64/mmu.rs");

/// The text of the function named `name`, up to its closing brace at column zero.
fn function_body<'a>(source: &'a str, name: &str) -> &'a str {
    let marker = format!("fn {name}");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("{name} is missing from mmu.rs"));
    let rest = &source[start..];
    let end = rest
        .find("\n}\n")
        .unwrap_or_else(|| panic!("{name} has no closing brace"));
    &rest[..end.saturating_add(2)]
}

#[test]
fn asid_snapshot_and_publication_share_the_table_interlock() {
    let body = function_body(MMU, "assign_and_publish");
    let lock = body
        .find("ASIDS.lock()")
        .expect("the assignment must take the ASIDS interlock");
    let snapshot = body
        .find("active_asids()")
        .expect("the active-ASID snapshot must exist");
    let publish = body
        .get(lock..)
        .and_then(|locked| locked.find("publish_user_asid("))
        .map(|offset| lock.saturating_add(offset))
        .expect("the assigned ASID must be published inside the interlock");
    assert!(
        lock < snapshot,
        "the active snapshot must be taken after ASIDS is locked, not before it"
    );
    assert!(
        snapshot < publish,
        "the published lease must follow the snapshot"
    );
    assert!(
        lock < publish,
        "the publication must stay inside the same interlock as the assignment"
    );
}

#[test]
fn switch_installs_the_published_assignment() {
    let body = function_body(MMU, "switch_ttbr0");
    assert!(
        body.contains("assign_and_publish(root)"),
        "switch_ttbr0 must install the assignment published under the interlock"
    );
    assert!(
        !body.contains("assign_asid("),
        "switch_ttbr0 must not use the old unlocked-assignment helper"
    );
}
