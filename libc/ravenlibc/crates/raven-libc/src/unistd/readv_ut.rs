// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use alloc::vec;
use alloc::vec::Vec;

use raven_libc_abi::fcntl;
use raven_libc_platform::Errno;
use raven_libc_platform::Platform;
use raven_libc_platform::backend::FakeSys;

#[test]
fn platform_readv_scatters_in_order() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"abcdef");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let mut first = [0u8; 2];
    let mut second = [0u8; 2];
    let mut bufs: [&mut [u8]; 2] = [&mut first, &mut second];
    assert_eq!(platform.readv(fd, &mut bufs), Ok(4));
    assert_eq!(&first, b"ab");
    assert_eq!(&second, b"cd");
}

#[test]
fn platform_readv_reports_a_partial_tail() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"abcde");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let mut first = [0u8; 4];
    let mut second = [0u8; 4];
    let mut bufs: [&mut [u8]; 2] = [&mut first, &mut second];
    assert_eq!(platform.readv(fd, &mut bufs), Ok(5));
    assert_eq!(&first, b"abcd");
    assert_eq!(&second, b"e\0\0\0");
}

#[test]
fn platform_readv_empty_vector_is_zero() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"x");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let mut bufs: [&mut [u8]; 0] = [];
    assert_eq!(platform.readv(fd, &mut bufs), Ok(0));
    assert_eq!(platform.readv(99, &mut bufs), Ok(0));
}

#[test]
fn platform_readv_rejects_a_write_only_descriptor() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_WRONLY as u32, 0)
        .expect("open");
    let mut buffer = [0u8; 4];
    let mut bufs: [&mut [u8]; 1] = [&mut buffer];
    assert_eq!(platform.readv(fd, &mut bufs), Err(Errno::EBADF));
}

#[test]
fn platform_readv_continues_above_the_bounce_limit() {
    let data: Vec<u8> = (0..70_000).map(|index| (index & 0xFF) as u8).collect();
    let fake = FakeSys::new();
    fake.file(b"/a", &data);
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let mut first = vec![0u8; 35_000];
    let mut second = vec![0u8; 35_000];
    let mut bufs: [&mut [u8]; 2] = [&mut first, &mut second];
    assert_eq!(platform.readv(fd, &mut bufs), Ok(70_000));
    assert!(first.iter().copied().eq(data.iter().copied().take(35_000)));
    assert!(second.iter().copied().eq(data.iter().copied().skip(35_000)));
}
