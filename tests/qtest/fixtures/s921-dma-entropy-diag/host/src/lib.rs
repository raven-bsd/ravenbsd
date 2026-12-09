// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S921 host count tests.
//!
//! The kernel binary has no host test target (`#![no_std] #![no_main]`), so these
//! tests read the exact production source and assert the path properties the
//! ticket measures. The guest qtest `s921-dma-entropy-diag` proves the runtime
//! behaviour (reclaim counts in the kernel log, GETRANDOM output, uname and
//! klog records); these tests guard the structure that makes those counts true.

#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../..")
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The source text of one `fn`/`pub fn`, from its signature to the matching brace.
fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("missing {signature}"));
    let mut depth = 0i32;
    let mut opened = false;
    for (offset, ch) in source[start..].char_indices() {
        match ch {
            '{' => {
                depth += 1;
                opened = true;
            }
            '}' => {
                depth -= 1;
                if opened && depth == 0 {
                    return &source[start..start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced {signature}");
}

fn usize_const(source: &str, name: &str) -> usize {
    let marker = format!("const {name}: usize = ");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("missing {marker}"))
        + marker.len();
    let rest = &source[start..];
    let end = rest
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|error| panic!("{name} is not an integer: {error}"))
}

#[test]
fn dma_teardown_reclaims_a_contiguous_run_in_one_batch() {
    let source = read("kernel/src/arch/x86_64/vtd.rs");
    let reclaim = function_body(&source, "fn free_frames(");
    assert!(
        reclaim.contains("frame::free_range("),
        "a revoked run must be released through one range free"
    );
    let released = function_body(&source, "fn free_released(");
    assert!(
        !released.contains("frame::free_frame("),
        "free_released must not fall back to one free per page on the contiguous path"
    );
    assert!(
        source.contains("vtd: reclaim domain="),
        "the reclaim batch must be measured in the kernel log"
    );
}

#[test]
fn bulk_getrandom_takes_one_pool_acquisition_per_kib() {
    let source = read("kernel/src/syscall/basic.rs");
    let chunk = usize_const(&source, "GETRANDOM_CHUNK");
    assert_eq!(chunk, 1024, "the donor keystream buffer is 1,024 bytes");
    // A 4 KiB bulk request: 4 acquisitions at 1 KiB, 16 at the old 256 bytes.
    assert_eq!(4096 / chunk, 4, "bulk GETRANDOM acquisition count");
    let body = function_body(&source, "pub fn getrandom(");
    assert!(
        body.contains("[0u8; GETRANDOM_CHUNK]"),
        "the staging bounce buffer must be the chunk size"
    );
    assert!(
        body.contains("time::entropy_read(out, nonblock)?"),
        "each chunk must still go through the qualified entropy entry"
    );
}

#[test]
fn uname_fast_path_reuses_the_boot_record() {
    let source = read("kernel/src/syscall/basic.rs");
    let fast = function_body(&source, "fn uname(");
    assert!(
        !fast.contains("CmdLine::parse"),
        "the fast path must not reparse the boot command line"
    );
    assert!(
        !fast.contains("format!"),
        "the fast path must not reformat the version string"
    );
    assert!(
        fast.contains("UNAME.lock()"),
        "the fast path must read the cached record"
    );
    let build = function_body(&source, "fn build_uname(");
    assert!(
        build.contains("CmdLine::parse"),
        "the boot record is built once from the command line"
    );
}

#[test]
fn klog_stages_outside_the_ring_lock() {
    let source = read("kernel/src/syscall/klog.rs");
    let read_body = function_body(&source, "pub fn read(");
    assert!(
        !read_body.contains("try_reserve_exact"),
        "the ring reader must allocate through the unlocked staging helper"
    );
    let stage = function_body(&source, "fn stage(");
    assert!(stage.contains("try_reserve_exact"));
    assert!(
        !stage.contains("RING"),
        "the staging helper must not touch the ring lock"
    );
}
