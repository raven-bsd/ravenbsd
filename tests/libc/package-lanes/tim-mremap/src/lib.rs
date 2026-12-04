// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! K655 host harness for the platform `mremap` primitive that the shell export
//! calls. The product `raven-libc` platform shell is target-only, so this lane
//! harness exercises the shared platform function directly.

#![allow(dead_code, unused_imports)]

use raven_abi::types::prot;
use raven_libc_abi::mman;
use raven_libc_platform::backend::FakeSys;
use raven_libc_platform::{Errno, Platform};

const PAGE: usize = raven_abi::PAGE_SIZE;

fn platform() -> Platform<FakeSys> {
    Platform::new(FakeSys::new())
}

fn map(platform: &Platform<FakeSys>, address: usize, len: usize) -> usize {
    let flags = if address == 0 {
        mman::MAP_PRIVATE | mman::MAP_ANONYMOUS
    } else {
        mman::MAP_PRIVATE | mman::MAP_ANONYMOUS | mman::MAP_FIXED
    };
    raven_libc_platform::mem::mmap(
        platform,
        address,
        len,
        (prot::READ | prot::WRITE) as i32,
        flags,
        -1,
        0,
    )
    .expect("mmap")
}

#[test]
fn mremap_an_unchanged_range_is_returned() {
    let platform = platform();
    let old = map(&platform, 0, PAGE);
    let got = raven_libc_platform::mem::mremap(&platform, old, PAGE, PAGE, 0).expect("mremap");
    assert_eq!(got, old);
    assert!(platform.backend().mapped(old).is_some());
}

#[test]
fn mremap_a_shrunken_range_releases_the_tail() {
    let platform = platform();
    let old = map(&platform, 0, 2 * PAGE);
    // FakeSys keys mappings by address; an adjacent fixed entry occupies the
    // tail address so the shrink's unmapping call is observable.
    map(&platform, old + PAGE, PAGE);
    let got = raven_libc_platform::mem::mremap(&platform, old, 2 * PAGE, PAGE, 0).expect("mremap");
    assert_eq!(got, old);
    assert!(platform.backend().mapped(old + PAGE).is_none());
    assert!(platform.backend().mapped(old).is_some());
}

#[test]
fn mremap_a_grow_without_maymove_is_enomem() {
    let platform = platform();
    let old = map(&platform, 0, PAGE);
    let error =
        raven_libc_platform::mem::mremap(&platform, old, PAGE, 2 * PAGE, 0).expect_err("grow");
    assert_eq!(error, Errno::ENOMEM);
    assert!(platform.backend().mapped(old).is_some());
}

#[test]
fn mremap_a_maymove_grow_is_enomem_and_leaves_the_mapping_alone() {
    let platform = platform();
    let old = map(&platform, 0, 2 * PAGE);
    let error =
        raven_libc_platform::mem::mremap(&platform, old, 2 * PAGE, 3 * PAGE, mman::MREMAP_MAYMOVE)
            .expect_err("move");
    assert_eq!(error, Errno::ENOMEM);
    assert!(platform.backend().mapped(old).is_some());
}

#[test]
fn mremap_a_fixed_request_is_enomem() {
    let platform = platform();
    let old = map(&platform, 0, PAGE);
    let error = raven_libc_platform::mem::mremap(
        &platform,
        old,
        PAGE,
        2 * PAGE,
        mman::MREMAP_MAYMOVE | mman::MREMAP_FIXED,
    )
    .expect_err("fixed");
    assert_eq!(error, Errno::ENOMEM);
    assert!(platform.backend().mapped(old).is_some());
}

#[test]
fn mremap_invalid_arguments_are_rejected() {
    let platform = platform();
    let old = map(&platform, 0, PAGE);
    assert_eq!(
        raven_libc_platform::mem::mremap(&platform, old, PAGE, 0, 0).expect_err("zero new"),
        Errno::EINVAL
    );
    assert_eq!(
        raven_libc_platform::mem::mremap(&platform, old, 0, PAGE, 0).expect_err("zero old"),
        Errno::EINVAL
    );
    assert_eq!(
        raven_libc_platform::mem::mremap(&platform, old + 1, PAGE, PAGE, 0).expect_err("unaligned"),
        Errno::EINVAL
    );
    assert_eq!(
        raven_libc_platform::mem::mremap(&platform, old, PAGE, PAGE, 0x8).expect_err("unknown"),
        Errno::EINVAL
    );
    assert_eq!(
        raven_libc_platform::mem::mremap(
            &platform,
            old,
            PAGE,
            PAGE,
            mman::MREMAP_MAYMOVE | mman::MREMAP_DONTUNMAP
        )
        .expect_err("dontunmap"),
        Errno::EINVAL
    );
    assert!(platform.backend().mapped(old).is_some());
}

#[test]
fn mremap_an_enormous_new_size_is_enomem() {
    let platform = platform();
    let old = map(&platform, 0, PAGE);
    let error = raven_libc_platform::mem::mremap(&platform, old, PAGE, isize::MAX as usize, 0)
        .expect_err("size");
    assert_eq!(error, Errno::ENOMEM);
}
