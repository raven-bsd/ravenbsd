// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for `Platform::posix_fallocate` validation and range extension.
//!
//! The fake backend records no file growth, so the success path is proven through the
//! injected `call` fault: a range past EOF must reach the server call, a range inside the
//! file must not.

use super::*;
use crate::backend::{FakeSys, Fault};

fn platform_with_file(data: &[u8]) -> Platform<FakeSys> {
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.file(b"/f", data);
    Platform::new(fake)
}

#[test]
fn posix_fallocate_rejects_invalid_ranges_before_the_descriptor() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(platform.posix_fallocate(-1, -1, 10), Err(Errno::EINVAL));
    assert_eq!(platform.posix_fallocate(-1, 0, 0), Err(Errno::EINVAL));
    assert_eq!(platform.posix_fallocate(-1, 0, -1), Err(Errno::EINVAL));
}

#[test]
fn posix_fallocate_reports_range_overflow_as_efbig() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(
        platform.posix_fallocate(-1, i64::MAX, i64::MAX),
        Err(Errno::EFBIG)
    );
}

#[test]
fn posix_fallocate_rejects_a_bad_descriptor() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(platform.posix_fallocate(-1, 0, 10), Err(Errno::EBADF));
}

#[test]
fn posix_fallocate_requires_a_writable_descriptor() {
    let platform = platform_with_file(b"data");
    let fd = platform.open(b"/f", fcntl::O_RDONLY as u32, 0).expect("open");
    assert_eq!(platform.posix_fallocate(fd, 0, 32), Err(Errno::EBADF));
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn posix_fallocate_on_a_pipe_is_espipe() {
    let platform = Platform::new(FakeSys::new());
    let (reader, writer) = platform.pipe().expect("pipe");
    assert_eq!(platform.posix_fallocate(reader, 0, 4), Err(Errno::ESPIPE));
    assert_eq!(platform.close(reader), Ok(()));
    assert_eq!(platform.close(writer), Ok(()));
}

#[test]
fn posix_fallocate_within_the_file_does_not_issue_a_server_call() {
    let platform = platform_with_file(b"data");
    let fd = platform
        .open(b"/f", fcntl::O_RDWR as u32, 0)
        .expect("open");
    // A call would surface the injected fault; a range already inside the 4-byte file must
    // return success without touching the server.
    platform.backend().fail_next(Fault::Call, Errno::EIO);
    assert_eq!(platform.posix_fallocate(fd, 0, 4), Ok(()));
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn posix_fallocate_extends_a_short_file_through_the_server() {
    let platform = platform_with_file(b"data");
    let fd = platform
        .open(b"/f", fcntl::O_RDWR as u32, 0)
        .expect("open");
    // The 4-byte file cannot satisfy a 32-byte request without the server call.
    platform.backend().fail_next(Fault::Call, Errno::ENOSPC);
    assert_eq!(platform.posix_fallocate(fd, 0, 32), Err(Errno::ENOSPC));
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn posix_fallocate_propagates_the_server_unsupported_error() {
    let platform = platform_with_file(b"data");
    let fd = platform
        .open(b"/f", fcntl::O_RDWR as u32, 0)
        .expect("open");
    platform
        .backend()
        .fail_next(Fault::Call, Errno::EOPNOTSUPP);
    assert_eq!(
        platform.posix_fallocate(fd, 0, 32),
        Err(Errno::EOPNOTSUPP)
    );
    assert_eq!(platform.close(fd), Ok(()));
}
