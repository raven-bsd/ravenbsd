// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `fallocate64` alias.

use core::ffi::c_int;

use raven_libc_abi::generated::fcntl::O_RDWR;
use raven_libc_platform::Errno;

use super::*;
use crate::ffi::errno;

fn open_file() -> (
    Platform<raven_libc_platform::FakeSys, raven_libc_platform::NoLock>,
    c_int,
) {
    let fake = raven_libc_platform::FakeSys::new();
    fake.file(b"/k621", b"data");
    let platform = Platform::new(fake);
    let fd = platform.open(b"/k621", O_RDWR as u32, 0).unwrap();
    (platform, fd)
}

#[test]
fn mode_zero_reports_the_missing_primitive_without_writing() {
    let (platform, fd) = open_file();
    errno::set_raw(0);

    assert_eq!(fallocate64_impl(&platform, fd, 0, 0, 4), -1);
    assert_eq!(errno::get(), Errno::EOPNOTSUPP.0.into());
}

#[test]
fn a_nonzero_mode_is_unsupported_before_the_descriptor_is_read() {
    errno::set_raw(0);

    assert_eq!(
        fallocate64_impl(
            &Platform::new(raven_libc_platform::FakeSys::new()),
            -1,
            1,
            0,
            4
        ),
        -1
    );
    assert_eq!(errno::get(), Errno::EOPNOTSUPP.0.into());
}

#[test]
fn a_bad_descriptor_preserves_the_platform_errno() {
    let platform = Platform::new(raven_libc_platform::FakeSys::new());
    errno::set_raw(0);

    assert_eq!(fallocate64_impl(&platform, -1, 0, 0, 4), -1);
    assert_eq!(errno::get(), Errno::EBADF.0.into());
}

#[test]
fn full_width_offsets_and_lengths_reach_the_platform() {
    let (platform, fd) = open_file();
    errno::set_raw(0);

    assert_eq!(fallocate64_impl(&platform, fd, 0, i64::MAX, i64::MAX), -1);
    assert_eq!(errno::get(), Errno::EOPNOTSUPP.0.into());
}
