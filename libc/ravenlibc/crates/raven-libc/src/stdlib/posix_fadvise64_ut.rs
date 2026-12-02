// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `posix_fadvise64` alias.

use core::ffi::c_int;

use raven_libc_abi::generated::fcntl::{
    O_RDWR, POSIX_FADV_DONTNEED, POSIX_FADV_NOREUSE, POSIX_FADV_NORMAL, POSIX_FADV_RANDOM,
    POSIX_FADV_SEQUENTIAL, POSIX_FADV_WILLNEED,
};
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
fn every_advice_accepts_full_width_offsets_and_lengths() {
    let (platform, fd) = open_file();
    let advices = [
        POSIX_FADV_NORMAL,
        POSIX_FADV_RANDOM,
        POSIX_FADV_SEQUENTIAL,
        POSIX_FADV_WILLNEED,
        POSIX_FADV_DONTNEED,
        POSIX_FADV_NOREUSE,
    ];
    for advice in advices {
        assert_eq!(
            posix_fadvise64_impl(&platform, fd, i64::MAX, i64::MAX, advice),
            0,
            "advice {advice}"
        );
    }
}

#[test]
fn success_leaves_errno_untouched() {
    let (platform, fd) = open_file();
    errno::set_raw(123);

    assert_eq!(
        posix_fadvise64_impl(&platform, fd, i64::MIN, i64::MAX, POSIX_FADV_SEQUENTIAL),
        0
    );
    assert_eq!(errno::get(), 123);
}

#[test]
fn a_bad_descriptor_is_ebadf() {
    let platform = Platform::new(raven_libc_platform::FakeSys::new());
    errno::set_raw(0);

    assert_eq!(
        posix_fadvise64_impl(&platform, -1, 0, 0, POSIX_FADV_NORMAL),
        -1
    );
    assert_eq!(errno::get(), Errno::EBADF.0.into());
}
