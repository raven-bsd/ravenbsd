// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S932 source conformance for the aarch64 ASID switch/rollover and root-retirement interlock.
//!
//! The guest proof (`aarch64-tlb-rollover`) exercises the real path under four CPUs, but a
//! losing race is timing-dependent: the kernel is allowed to be correct by construction instead
//! of by a lucky schedule. These assertions pin that construction: the active-ASID snapshot,
//! assignment, hardware TTBR0 installation and publication are inside the same `ASIDS` critical
//! section; root retirement holds the same interlock through completed invalidation.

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
fn asid_assignment_install_and_publication_share_the_table_interlock() {
    let body = function_body(MMU, "install_ttbr0");
    let lock = body
        .find("ASIDS.lock()")
        .expect("the assignment must take the ASIDS interlock");
    let snapshot = body
        .find("active_asids()")
        .expect("the active-ASID snapshot must exist");
    let install = body
        .find("msr ttbr0_el1")
        .expect("the hardware TTBR0 switch must be in the locked installer");
    let publish = body
        .find("publish_user_asid(")
        .expect("the assigned ASID must be published inside the interlock");
    let release = body
        .find("drop(table)")
        .expect("the interlock guard must be explicitly released");
    assert!(
        lock < snapshot,
        "the active snapshot must be taken after ASIDS is locked, not before it"
    );
    assert!(
        snapshot < install,
        "the assignment/snapshot must precede the hardware TTBR0 write"
    );
    assert!(
        install < publish,
        "publication must follow completed installation, not precede it"
    );
    assert!(
        publish < release,
        "publication must stay inside the same interlock as the installation"
    );
}

#[test]
fn switch_installs_through_the_locked_installer() {
    let body = function_body(MMU, "switch_ttbr0");
    let install = body
        .find("install_ttbr0(root, cpu)")
        .expect("switch_ttbr0 must use the locked installer helper");
    assert!(
        body.find("assign_and_publish(").is_none() && body.find("assign_asid(").is_none(),
        "switch_ttbr0 must not use an unlocked assignment helper"
    );
    assert!(
        body[install..].contains("complete_activation(activation)"),
        "current-root publication must follow the locked hardware installation"
    );
}

#[test]
fn retirement_retires_lease_and_completes_invalidation_under_the_interlock() {
    let body = function_body(MMU, "retire_user_root");
    let lock = body
        .find("ASIDS.lock()")
        .expect("root retirement must take the ASIDS interlock");
    let retire = body
        .find("retire_root_with_invalidation(")
        .expect("root retirement must remove the root lease");
    let flush = body
        .find("tlb_flush_all()")
        .expect("root retirement must complete an all-ASID/global invalidation");
    let release = body
        .find("drop(table)")
        .expect("the interlock guard must be released after invalidation");
    assert!(
        lock < retire,
        "lease retirement must occur inside the ASIDS interlock"
    );
    assert!(
        retire < flush,
        "the completed invalidation must follow lease retirement under the same interlock"
    );
    assert!(
        flush < release,
        "invalidation must complete before the ASIDS interlock is released"
    );
}
