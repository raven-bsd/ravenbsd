// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S1004 path `..` component-order qtest fixture.
//!
//! The fixture starts initfsd/ramfsd/vfsd directly and drives the public libc `open`/`openat`
//! entries. A missing component before `..` must make the lookup fail as `ENOENT`, and `..`
//! after a symbolic link must step to the target directory's parent, not the lexical parent.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // libc C entry points; every call follows the C contract.

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

use core::ffi::{c_char, c_int};

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{AT_FDCWD, O_DIRECTORY};
use raven_proto_fs::O_RDONLY;
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};

entry!(main);

const DIR: &str = "/tmp/path-dotdot";
const PRESENT: &str = "/tmp/path-dotdot/present";
const SUB: &str = "/tmp/path-dotdot/sub";
const TARGET: &str = "/tmp/path-dotdot/sub/target";
const MARKER: &str = "/tmp/path-dotdot/sub/marker";
const LINK: &str = "/tmp/path-dotdot/link";

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int) -> c_int;
    fn openat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int;
    fn chdir(path: *const c_char) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("path-dotdot: ok");
            0
        }
        Err(message) => {
            println!("path-dotdot: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    start_services()?;
    setup()?;
    missing_before_parent()?;
    symlink_parent()?;
    relative_cwd()?;
    Ok(())
}

fn start_services() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map".to_string())?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse".to_string())?;
    for (path, scheme) in [
        ("/usr/libexec/initfsd", "initfs:"),
        ("/usr/libexec/ramfsd", "ramfs:"),
        ("/usr/libexec/vfsd", "file:"),
    ] {
        spawn(
            &initfs,
            path,
            &SpawnOptions {
                args: &[],
                env: &[],
            },
        )
        .map_err(|error| format!("spawn {path}: {error:?}"))?;
        wait_scheme(scheme)?;
    }
    println!("path-dotdot: services ok");
    Ok(())
}

fn wait_scheme(scheme: &str) -> Result<(), String> {
    for _ in 0..3000 {
        if fs::open(scheme, O_RDONLY).is_ok() {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("scheme {scheme} timeout"))
}

fn setup() -> Result<(), String> {
    mkdir(DIR)?;
    mkdir(PRESENT)?;
    mkdir(SUB)?;
    mkdir(TARGET)?;
    mkdir(MARKER)?;
    // `link` is a relative link to `sub/target`: its parent is `sub`, not the lexical `DIR`.
    fs::symlink(LINK, "sub/target").map_err(|error| format!("symlink: {}", error.description()))?;
    println!("path-dotdot: setup ok");
    Ok(())
}

fn mkdir(path: &str) -> Result<(), String> {
    match fs::mkdir(path, 0o755) {
        Ok(()) | Err(Errno::EEXIST) => Ok(()),
        Err(error) => Err(format!("mkdir {path}: {}", error.description())),
    }
}

fn missing_before_parent() -> Result<(), String> {
    expect_open_errno(
        "/tmp/path-dotdot/missing/../present",
        Errno::ENOENT,
        "open missing/../present",
    )?;
    expect_openat_errno(
        "/tmp/path-dotdot/missing/../present",
        Errno::ENOENT,
        "openat missing/../present",
    )?;
    // Positive control: the same directory without the erased component opens.
    expect_open_ok(PRESENT, "open present")?;
    println!("path-dotdot: missing-before-parent ok");
    Ok(())
}

fn symlink_parent() -> Result<(), String> {
    // `link/..` must be `sub`, so `marker` exists there. The lexical parent (`DIR`) has no
    // `marker`; the old collapsing resolver would have looked there and failed.
    expect_open_errno(
        "/tmp/path-dotdot/marker",
        Errno::ENOENT,
        "open lexical marker",
    )?;
    expect_open_ok("/tmp/path-dotdot/link/../marker", "open link/../marker")?;
    expect_openat_ok("/tmp/path-dotdot/link/../marker", "openat link/../marker")?;
    println!("path-dotdot: symlink-parent ok");
    Ok(())
}

fn relative_cwd() -> Result<(), String> {
    if with_path(DIR, |pointer| unsafe { chdir(pointer) }) != 0 {
        return Err(format!("chdir {DIR}: errno {}", libc_errno()));
    }
    expect_open_errno(
        "missing/../present",
        Errno::ENOENT,
        "relative missing/../present",
    )?;
    expect_open_ok("link/../marker", "relative link/../marker")?;
    println!("path-dotdot: relative-cwd ok");
    Ok(())
}

fn expect_open_ok(path: &str, label: &str) -> Result<(), String> {
    let fd = with_path(path, |pointer| unsafe { open(pointer, directory_flags()) });
    finish_ok(fd, label)
}

fn expect_openat_ok(path: &str, label: &str) -> Result<(), String> {
    let fd = with_path(path, |pointer| unsafe {
        openat(AT_FDCWD, pointer, directory_flags())
    });
    finish_ok(fd, label)
}

fn expect_open_errno(path: &str, expected: Errno, label: &str) -> Result<(), String> {
    let fd = with_path(path, |pointer| unsafe { open(pointer, directory_flags()) });
    finish_errno(fd, expected, label)
}

fn expect_openat_errno(path: &str, expected: Errno, label: &str) -> Result<(), String> {
    let fd = with_path(path, |pointer| unsafe {
        openat(AT_FDCWD, pointer, directory_flags())
    });
    finish_errno(fd, expected, label)
}

fn finish_ok(fd: c_int, label: &str) -> Result<(), String> {
    if fd < 0 {
        return Err(format!("{label}: open errno {}", libc_errno()));
    }
    // SAFETY: `fd` is the descriptor just returned by open/openat.
    unsafe { close(fd) };
    Ok(())
}

fn finish_errno(fd: c_int, expected: Errno, label: &str) -> Result<(), String> {
    if fd >= 0 {
        // SAFETY: a successful open returned this descriptor.
        unsafe { close(fd) };
        return Err(format!("{label}: unexpectedly opened"));
    }
    let errno = libc_errno();
    if errno == i32::from(expected.0) {
        Ok(())
    } else {
        Err(format!("{label}: errno {errno}, expected {}", expected.0))
    }
}

fn directory_flags() -> c_int {
    // `O_RDONLY` is zero; the directory bit makes the target type explicit.
    O_DIRECTORY
}

fn with_path<T>(path: &str, run: impl FnOnce(*const c_char) -> T) -> T {
    let mut buffer = [0u8; 256];
    let bytes = path.as_bytes();
    buffer[..bytes.len()].copy_from_slice(bytes);
    run(buffer.as_ptr().cast())
}

fn libc_errno() -> c_int {
    // SAFETY: `__errno_location` returns this thread's writable errno slot.
    unsafe { *__errno_location() }
}
