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
use raven_libc_abi::fcntl::AT_FDCWD;
use raven_proto_fs::{O_CREAT, O_RDONLY, O_RDWR};
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};

entry!(main);

const DIR: &str = "/tmp/path-dotdot";
const PRESENT: &str = "/tmp/path-dotdot/present";
const PRESENT_FILE: &str = "/tmp/path-dotdot/present/file";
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
        ("/sbin/initfsd", "initfs:"),
        ("/sbin/ramfsd", "ramfs:"),
        ("/sbin/vfsd", "file:"),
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
    create(PRESENT_FILE)?;
    create(MARKER)?;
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

fn create(path: &str) -> Result<(), String> {
    let mut file = fs::open(path, O_CREAT | O_RDWR)
        .map_err(|error| format!("create {path}: {}", error.description()))?;
    file.write(b"x")
        .map_err(|error| format!("write {path}: {}", error.description()))?;
    file.close()
        .map_err(|error| format!("close {path}: {}", error.description()))
}

fn missing_before_parent() -> Result<(), String> {
    expect_open_errno(
        "/tmp/path-dotdot/missing/../present/file",
        Errno::ENOENT.0,
        "open missing/../present/file",
    )?;
    expect_openat_errno(
        "/tmp/path-dotdot/missing/../present/file",
        Errno::ENOENT.0,
        "openat missing/../present/file",
    )?;
    // Positive control: the same file without the erased component opens.
    expect_open_ok(PRESENT_FILE, "open present/file")?;
    println!("path-dotdot: missing-before-parent ok");
    Ok(())
}

fn symlink_parent() -> Result<(), String> {
    // `link/..` must be `sub`, so `marker` exists there. The lexical parent (`DIR`) has no
    // `marker`; the old collapsing resolver would have looked there and failed.
    expect_open_errno(
        "/tmp/path-dotdot/marker",
        Errno::ENOENT.0,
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
        "missing/../present/file",
        Errno::ENOENT.0,
        "relative missing/../present/file",
    )?;
    expect_open_ok("link/../marker", "relative link/../marker")?;
    println!("path-dotdot: relative-cwd ok");
    Ok(())
}

fn expect_open_ok(path: &str, label: &str) -> Result<(), String> {
    let fd = with_path(path, |pointer| unsafe { open(pointer, O_RDONLY as c_int) });
    if fd < 0 {
        return Err(format!("{label}: open errno {}", libc_errno()));
    }
    // SAFETY: `fd` is the descriptor just returned by `open`.
    unsafe { close(fd) };
    Ok(())
}

fn expect_openat_ok(path: &str, label: &str) -> Result<(), String> {
    let fd = with_path(path, |pointer| unsafe {
        openat(AT_FDCWD, pointer, O_RDONLY as c_int)
    });
    if fd < 0 {
        return Err(format!("{label}: openat errno {}", libc_errno()));
    }
    // SAFETY: `fd` is the descriptor just returned by `openat`.
    unsafe { close(fd) };
    Ok(())
}

fn expect_open_errno(path: &str, expected: c_int, label: &str) -> Result<(), String> {
    let fd = with_path(path, |pointer| unsafe { open(pointer, O_RDONLY as c_int) });
    expect_errno(fd, expected, label)
}

fn expect_openat_errno(path: &str, expected: c_int, label: &str) -> Result<(), String> {
    let fd = with_path(path, |pointer| unsafe {
        openat(AT_FDCWD, pointer, O_RDONLY as c_int)
    });
    expect_errno(fd, expected, label)
}

fn expect_errno(fd: c_int, expected: c_int, label: &str) -> Result<(), String> {
    if fd >= 0 {
        // SAFETY: a successful open returned this descriptor.
        unsafe { close(fd) };
        return Err(format!("{label}: unexpectedly opened"));
    }
    let errno = libc_errno();
    if errno == expected {
        Ok(())
    } else {
        Err(format!("{label}: errno {errno}, expected {expected}"))
    }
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
