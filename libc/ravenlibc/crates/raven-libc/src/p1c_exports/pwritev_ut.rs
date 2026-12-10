// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the positioned vectored write.

use raven_libc_abi::fcntl;
use raven_libc_platform::compat::pwritev;
use raven_libc_platform::{Errno, FakeSys, Platform};

const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;

fn file(data: &[u8]) -> (Platform<FakeSys>, i32) {
    let fake = FakeSys::new();
    fake.file(b"/a", data);
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_RDWR as u32, 0)
        .expect("open");
    (platform, fd)
}

#[test]
fn pwritev_writes_regular_file_without_moving_the_cursor() {
    let (platform, fd) = file(b"abcdefgh");
    assert_eq!(platform.lseek(fd, 2, SEEK_SET), Ok(2));

    let bufs: [&[u8]; 2] = [b"UV", b"W"];
    assert_eq!(pwritev(&platform, fd, &bufs, 1), Ok(3));
    assert_eq!(platform.backend().contents(b"/a"), Some(b"aUVWefgh".to_vec()));
    assert_eq!(platform.lseek(fd, 0, SEEK_CUR), Ok(2));
}

#[test]
fn pwritev_rejects_a_bad_descriptor() {
    let (platform, _fd) = file(b"abc");
    let bufs: [&[u8]; 1] = [b"x"];
    assert_eq!(pwritev(&platform, -1, &bufs, 0), Err(Errno::EBADF));
}

#[test]
fn pwritev_rejects_a_negative_offset() {
    let (platform, fd) = file(b"abc");
    let bufs: [&[u8]; 1] = [b"x"];
    assert_eq!(pwritev(&platform, fd, &bufs, -1), Err(Errno::EINVAL));
}

#[test]
fn pwritev_empty_vector_returns_zero() {
    let (platform, fd) = file(b"abc");
    assert_eq!(pwritev(&platform, fd, &[], 0), Ok(0));
}
