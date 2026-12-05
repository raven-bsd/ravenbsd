// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for `readahead`.

use core::ffi::c_int;

use raven_libc_abi::generated::fcntl::O_RDONLY;
use raven_libc_platform::{Errno, FakeSys, NoLock, Platform};

use super::*;
use crate::ffi::errno;

fn open_file() -> (Platform<FakeSys, NoLock>, c_int) {
    let fake = FakeSys::new();
    fake.file(b"/k600-readahead", b"data");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/k600-readahead", O_RDONLY as u32, 0)
        .unwrap();
    (platform, fd)
}

#[test]
fn a_readable_file_accepts_the_willneed_advice() {
    let (platform, fd) = open_file();
    errno::set_raw(0);

    assert_eq!(readahead_impl(&platform, fd, 0, 4), 0);
    assert_eq!(errno::get(), 0);
}

#[test]
fn a_bad_descriptor_reports_ebadf() {
    let platform = Platform::new(FakeSys::new());
    errno::set_raw(0);

    assert_eq!(readahead_impl(&platform, -1, 0, 4), -1);
    assert_eq!(errno::get(), Errno::EBADF.0.into());
}

#[test]
fn a_pipe_is_not_prefetchable() {
    let platform = Platform::new(FakeSys::new());
    let (read_end, _write_end) = platform.pipe().unwrap();
    errno::set_raw(0);

    assert_eq!(readahead_impl(&platform, read_end, 0, 4), -1);
    assert_eq!(errno::get(), Errno::ESPIPE.0.into());
}

#[test]
fn a_negative_offset_is_einval_before_the_descriptor_is_read() {
    let platform = Platform::new(FakeSys::new());
    errno::set_raw(0);

    assert_eq!(readahead_impl(&platform, -1, -1, 4), -1);
    assert_eq!(errno::get(), Errno::EINVAL.0.into());
}

#[test]
fn a_zero_length_request_is_a_successful_noop() {
    let (platform, fd) = open_file();
    errno::set_raw(0);

    assert_eq!(readahead_impl(&platform, fd, 0, 0), 0);
    assert_eq!(errno::get(), 0);
}
