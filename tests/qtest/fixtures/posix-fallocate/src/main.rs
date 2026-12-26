// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S972 end-to-end `posix_fallocate`.
//!
//! Starts `initfsd`, `ramfsd` and `vfsd`, then drives the real `Platform` against a ramfs
//! file: the invalid-range and descriptor precedence, a successful range reservation past EOF
//! with the existing prefix and zero-filled new range, the no-shrink rule, a refused
//! reservation that leaves the size unchanged, and the read-only descriptor error. Every
//! printed row states the observed file size or error.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{O_CREAT, O_RDONLY, O_RDWR, O_TRUNC};
use raven_libc_platform::{Platform, RealSys};
use raven_libc_sys::sys;
use raven_proto_fs::OpenFlags;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};

entry!(main);

const PATH: &[u8] = b"/tmp/posix-fallocate.dat";
const SIZE: usize = 4096;

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("posix-fallocate: ok");
            0
        }
        Err(message) => {
            println!("posix-fallocate: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    start_services()?;
    println!("posix-fallocate: start");

    let platform = Platform::new(RealSys);
    let _ = platform.unlink(PATH);
    let fd = platform
        .open(PATH, (O_RDWR | O_CREAT | O_TRUNC) as u32, 0o644)
        .map_err(|error| format!("open: {}", error.description()))?;

    expect_error(&platform, fd, -1, 10, Errno::EINVAL, "negative offset")?;
    expect_error(&platform, fd, 0, 0, Errno::EINVAL, "zero length")?;
    expect_error(&platform, fd, 0, -1, Errno::EINVAL, "negative length")?;
    expect_error(&platform, -1, 0, 10, Errno::EBADF, "bad descriptor")?;
    expect_error(
        &platform,
        fd,
        i64::MAX,
        i64::MAX,
        Errno::EFBIG,
        "range overflow",
    )?;

    let reader = platform
        .open(PATH, O_RDONLY as u32, 0)
        .map_err(|error| format!("open read-only: {}", error.description()))?;
    expect_error(
        &platform,
        reader,
        0,
        10,
        Errno::EBADF,
        "read-only descriptor",
    )?;
    let _ = platform.close(reader);

    platform
        .write(fd, b"hello")
        .map_err(|error| format!("write: {}", error.description()))?;
    platform
        .posix_fallocate(fd, 0, SIZE as i64)
        .map_err(|error| format!("extend: {}", error.description()))?;
    let stat = platform
        .fstat(fd)
        .map_err(|error| format!("fstat: {}", error.description()))?;
    if stat.st_size != SIZE as i64 {
        return Err(format!("extended size {}, expected {SIZE}", stat.st_size));
    }
    platform
        .lseek(fd, 0, 0)
        .map_err(|error| format!("seek: {}", error.description()))?;
    let mut buffer = alloc::vec![0u8; SIZE];
    let count = platform
        .read(fd, &mut buffer)
        .map_err(|error| format!("read: {}", error.description()))?;
    if count != SIZE {
        return Err(format!("read {count} bytes, expected {SIZE}"));
    }
    if &buffer[..5] != b"hello" {
        return Err(String::from("existing prefix changed"));
    }
    if buffer[5..].iter().any(|byte| *byte != 0) {
        return Err(String::from("new range is not zero-filled"));
    }
    println!("posix-fallocate: reserve size={SIZE} content ok");

    platform
        .posix_fallocate(fd, 0, 10)
        .map_err(|error| format!("inside: {}", error.description()))?;
    let stat = platform
        .fstat(fd)
        .map_err(|error| format!("fstat inside: {}", error.description()))?;
    if stat.st_size != SIZE as i64 {
        return Err(format!("inside range shrank to {}", stat.st_size));
    }
    println!("posix-fallocate: inside size={SIZE}");

    // A refused reservation reports ENOSPC and leaves the file size unchanged.
    expect_error(
        &platform,
        fd,
        0,
        1 << 40,
        Errno::ENOSPC,
        "refused reservation",
    )?;
    let stat = platform
        .fstat(fd)
        .map_err(|error| format!("fstat refused: {}", error.description()))?;
    if stat.st_size != SIZE as i64 {
        return Err(format!("refused reservation changed size to {}", stat.st_size));
    }
    println!("posix-fallocate: refused size={SIZE}");

    let _ = platform.close(fd);
    let _ = platform.unlink(PATH);
    Ok(())
}

fn expect_error(
    platform: &Platform<RealSys>,
    fd: i32,
    offset: i64,
    len: i64,
    expected: Errno,
    what: &str,
) -> Result<(), String> {
    match platform.posix_fallocate(fd, offset, len) {
        Err(error) if error == expected => Ok(()),
        other => Err(format!("{what}: got {other:?}, expected {expected:?}")),
    }
}

fn start_services() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| String::from("initfs map"))?;
    let initfs = Initfs::parse(image).map_err(|_| String::from("initfs parse"))?;
    for path in ["/usr/libexec/initfsd", "/usr/libexec/ramfsd", "/usr/libexec/vfsd"] {
        spawn(
            &initfs,
            path,
            &SpawnOptions {
                args: &[],
                env: &[],
            },
        )
        .map_err(|_| format!("spawn {path}"))?;
        let scheme = match path {
            "/usr/libexec/initfsd" => "initfs:",
            "/usr/libexec/ramfsd" => "ramfs:",
            _ => "file:",
        };
        wait_scheme(scheme)?;
    }
    println!("posix-fallocate: services ok");
    Ok(())
}

fn wait_scheme(scheme: &str) -> Result<(), String> {
    for _ in 0..3000 {
        if sys::open(scheme.as_bytes(), u32::from(OpenFlags::READ.to_wire()), 0).is_ok() {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("scheme {scheme} timeout"))
}
