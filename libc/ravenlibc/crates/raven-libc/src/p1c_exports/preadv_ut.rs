// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the positioned vectored read.

use raven_libc_abi::fcntl;
use raven_libc_platform::compat::preadv;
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
fn preadv_reads_regular_file_without_moving_the_cursor() {
    let (platform, fd) = file(b"abcdefgh");
    assert_eq!(platform.lseek(fd, 2, SEEK_SET), Ok(2));

    let mut first = [0u8; 3];
    let mut second = [0u8; 4];
    let mut bufs: [&mut [u8]; 2] = [&mut first, &mut second];
    assert_eq!(preadv(&platform, fd, &mut bufs, 1), Ok(7));
    assert_eq!(&first, b"bcd");
    assert_eq!(&second, b"efgh");
    assert_eq!(platform.lseek(fd, 0, SEEK_CUR), Ok(2));
}

#[test]
fn preadv_reports_a_partial_vector_at_eof() {
    let (platform, fd) = file(b"abcde");

    let mut first = [0u8; 4];
    let mut second = [0u8; 4];
    let mut bufs: [&mut [u8]; 2] = [&mut first, &mut second];
    assert_eq!(preadv(&platform, fd, &mut bufs, 0), Ok(5));
    assert_eq!(&first, b"abcd");
    assert_eq!(second[0], b'e');
}

#[test]
fn preadv_rejects_a_bad_descriptor() {
    let (platform, _fd) = file(b"abc");
    let mut buf = [0u8; 3];
    let mut bufs: [&mut [u8]; 1] = [&mut buf];
    assert_eq!(preadv(&platform, -1, &mut bufs, 0), Err(Errno::EBADF));
}

#[test]
fn preadv_rejects_a_negative_offset() {
    let (platform, fd) = file(b"abc");
    let mut buf = [0u8; 3];
    let mut bufs: [&mut [u8]; 1] = [&mut buf];
    assert_eq!(preadv(&platform, fd, &mut bufs, -1), Err(Errno::EINVAL));
}

#[test]
fn preadv_empty_vector_returns_zero() {
    let (platform, fd) = file(b"abc");
    assert_eq!(preadv(&platform, fd, &mut [], 0), Ok(0));
}
