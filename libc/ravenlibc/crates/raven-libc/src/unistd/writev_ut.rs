// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use alloc::vec::Vec;

use raven_libc_abi::fcntl;
use raven_libc_platform::Errno;
use raven_libc_platform::Platform;
use raven_libc_platform::backend::FakeSys;

#[test]
fn platform_writev_gathers_in_order() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_WRONLY as u32, 0)
        .expect("open");
    assert_eq!(platform.writev(fd, &[b"ab", b"cd"]), Ok(4));
    assert_eq!(
        platform.backend().contents(b"/a").as_deref(),
        Some(b"abcd".as_slice())
    );
}

#[test]
fn platform_writev_empty_vector_is_zero() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_WRONLY as u32, 0)
        .expect("open");
    assert_eq!(platform.writev(fd, &[]), Ok(0));
    assert_eq!(platform.writev(99, &[]), Ok(0));
}

#[test]
fn platform_writev_rejects_a_read_only_descriptor() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_RDONLY as u32, 0)
        .expect("open");
    assert_eq!(platform.writev(fd, &[b"x"]), Err(Errno::EBADF));
}

#[test]
fn platform_writev_continues_above_the_bounce_limit() {
    let first: Vec<u8> = (0..35_000).map(|index| (index & 0xFF) as u8).collect();
    let second: Vec<u8> = (0..35_000).map(|index| (index & 0xFF) as u8).collect();
    let fake = FakeSys::new();
    fake.file(b"/a", b"");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", fcntl::O_WRONLY as u32, 0)
        .expect("open");
    assert_eq!(platform.writev(fd, &[&first, &second]), Ok(70_000));
    let stored = platform.backend().contents(b"/a").expect("contents");
    assert_eq!(stored.len(), 70_000);
    let mut expected = first.clone();
    expected.extend_from_slice(&second);
    assert!(stored == expected);
}
