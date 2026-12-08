// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S884 assertions: the vendored RavenBSD `libc` module and the shipped C headers
//! agree on every declaration both of them expose, on both acceptance architectures.

use super::*;

fn check_arch(arch: &str) {
    let repo = repo_root();
    let (constants, records) = parse_module(module_text());
    assert!(
        constants.len() > 1_000,
        "{arch}: parsed only {} constants",
        constants.len()
    );
    assert!(
        records.len() > 50,
        "{arch}: parsed only {} records",
        records.len()
    );
    let c = c_measure(&repo, arch, &constants, &records)
        .unwrap_or_else(|error| panic!("{arch}: C measurement failed: {error}"));
    assert!(
        c.constants.len() > 1_000,
        "{arch}: measured only {} C constants",
        c.constants.len()
    );
    let rust = rust_measure(&repo, arch, &constants, &records, &c)
        .unwrap_or_else(|error| panic!("{arch}: Rust measurement failed: {error}"));
    let mut findings = compare(&c, &rust, &constants);
    findings.extend(uncovered_c_fields(&records, &c));

    // A declaration the C probe dropped is only allowed when the shipped headers do
    // not mention it at all; otherwise the check would quietly skip a real C name.
    for constant in &constants {
        if is_integer_type(&constant.ty)
            && !c.constants.contains_key(&constant.name)
            && header_mentions(&repo, arch, &constant.name)
        {
            findings.push(format!(
                "{}: the headers declare it but the C probe could not measure it",
                constant.name
            ));
        }
    }
    for record in &records {
        if !c.records.contains_key(&record.name) && header_mentions(&repo, arch, &record.name) {
            findings.push(format!(
                "{}: the headers declare it but the C probe could not measure it",
                record.name
            ));
        }
    }

    assert!(
        findings.is_empty(),
        "{arch}: {} C/Rust ABI finding(s):\n{}",
        findings.len(),
        findings.join("\n")
    );
}

#[test]
fn c_and_rust_abi_agree_on_x86_64() {
    check_arch("x86_64");
}

#[test]
fn c_and_rust_abi_agree_on_aarch64() {
    check_arch("aarch64");
}

#[test]
fn epoll_event_is_measured_on_both_architectures() {
    let repo = repo_root();
    let (constants, records) = parse_module(module_text());
    for arch in ARCHES {
        let c = c_measure(&repo, arch, &constants, &records).expect("C measurement");
        let record = c.records.get("epoll_event").expect("epoll_event record");
        let (size, offset) = if *arch == "x86_64" { (12, 4) } else { (16, 8) };
        assert_eq!(record.size, size, "{arch}: epoll_event size");
        assert_eq!(
            record.offsets.get("u64").copied(),
            Some(offset),
            "{arch}: epoll_event data offset"
        );
    }
}
