// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S994 `access(2)`/`faccessat` credential and follow-mode qtest fixture.
//!
//! The fixture starts as root, creates the permission matrix, then uses the public libc entries
//! to check the real/effective selection and `AT_EACCESS`/`AT_SYMLINK_NOFOLLOW`. A final drop to
//! uid/gid 1000 checks the non-root owner/group/other classes and that a symlink is not followed
//! for `AT_SYMLINK_NOFOLLOW`.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // libc C entry points; every call follows the C contract.

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

use core::ffi::{c_char, c_int};

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{AT_EACCESS, AT_FDCWD, AT_SYMLINK_NOFOLLOW, R_OK, W_OK, X_OK};
use raven_proto_fs::{O_CREAT, O_RDONLY, O_RDWR};
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};

entry!(main);

const DIR: &str = "/tmp/access-rights";
const F600: &str = "/tmp/access-rights/f600";
const F640: &str = "/tmp/access-rights/f640";
const F644: &str = "/tmp/access-rights/f644";
const F755: &str = "/tmp/access-rights/f755";
const SECRET: &str = "/tmp/access-rights/secret";
const LINK_SECRET: &str = "/tmp/access-rights/link-secret";
const DIR700: &str = "/tmp/access-rights/dir700";

unsafe extern "C" {
    fn access(path: *const c_char, mode: c_int) -> c_int;
    fn faccessat(dirfd: c_int, path: *const c_char, mode: c_int, flags: c_int) -> c_int;
    fn setgroups(size: c_int, list: *const u32) -> c_int;
    fn setresuid(ruid: u32, euid: u32, suid: u32) -> c_int;
    fn setresgid(rgid: u32, egid: u32, sgid: u32) -> c_int;
    fn __errno_location() -> *mut c_int;
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("access-rights: ok");
            0
        }
        Err(message) => {
            println!("access-rights: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    start_services()?;
    setup()?;
    root_checks()?;
    distinct_checks()?;
    user_checks()?;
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
    println!("access-rights: services ok");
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
    match fs::mkdir(DIR, 0o755) {
        Ok(()) | Err(Errno::EEXIST) => {}
        Err(error) => return Err(format!("mkdir root: {}", error.description())),
    }
    create(F600, 0o600)?;
    create(F640, 0o640)?;
    create(F644, 0o644)?;
    create(F755, 0o755)?;
    create(SECRET, 0o000)?;
    fs::symlink(LINK_SECRET, "secret")
        .map_err(|error| format!("symlink: {}", error.description()))?;
    fs::mkdir(DIR700, 0o700).map_err(|error| format!("mkdir dir700: {}", error.description()))?;
    Ok(())
}

fn create(path: &str, mode: u32) -> Result<(), String> {
    let mut file = fs::open(path, O_CREAT | O_RDWR)
        .map_err(|error| format!("create {path}: {}", error.description()))?;
    file.write(b"x")
        .map_err(|error| format!("write {path}: {}", error.description()))?;
    file.close()
        .map_err(|error| format!("close {path}: {}", error.description()))?;
    fs::chmod(path, mode).map_err(|error| format!("chmod {path}: {}", error.description()))
}

fn root_checks() -> Result<(), String> {
    expect_access(F640, R_OK, true, "root f640 read")?;
    expect_access(F640, W_OK, true, "root f640 write")?;
    expect_access(F640, X_OK, false, "root f640 exec")?;
    expect_access(F755, X_OK, true, "root f755 exec")?;
    expect_faccessat(F755, X_OK, 0, true, "root faccessat f755 exec")?;
    println!("access-rights: root ok");
    Ok(())
}

fn distinct_checks() -> Result<(), String> {
    set_identity(1000, 0, 0)?;
    expect_access(F600, R_OK, false, "real f600 read")?;
    expect_faccessat(F600, R_OK, AT_EACCESS, true, "effective f600 read")?;
    expect_access(F644, R_OK, true, "real f644 read")?;
    expect_access(F644, W_OK, false, "real f644 write")?;
    expect_faccessat(F644, W_OK, AT_EACCESS, true, "effective f644 write")?;
    expect_access(F755, X_OK, true, "real f755 exec")?;
    expect_access(F644, X_OK, false, "real f644 exec")?;
    println!("access-rights: real-effective ok");
    Ok(())
}

fn user_checks() -> Result<(), String> {
    set_identity(1000, 1000, 1000)?;
    expect_access(F600, R_OK, false, "uid1000 f600 read")?;
    expect_access(F644, R_OK, true, "uid1000 f644 read")?;
    expect_access(F644, W_OK, false, "uid1000 f644 write")?;
    expect_access(F755, X_OK, true, "uid1000 f755 exec")?;
    expect_access(F644, X_OK, false, "uid1000 f644 exec")?;
    expect_access(DIR700, X_OK, false, "uid1000 dir700 search")?;
    expect_access(DIR, X_OK, true, "uid1000 root search")?;
    expect_faccessat(F644, R_OK, 0, true, "uid1000 faccessat f644 read")?;
    expect_access(LINK_SECRET, R_OK, false, "uid1000 follows secret")?;
    expect_faccessat(
        LINK_SECRET,
        R_OK,
        AT_SYMLINK_NOFOLLOW,
        true,
        "uid1000 lstat symlink",
    )?;
    println!("access-rights: uid1000 ok");
    Ok(())
}

fn set_identity(real: u32, effective: u32, saved: u32) -> Result<(), String> {
    // SAFETY: a zero-length supplementary group list is accepted with a null pointer.
    if unsafe { setgroups(0, core::ptr::null()) } < 0 {
        return Err(format!("setgroups: errno {}", libc_errno()));
    }
    // SAFETY: scalar ids; the effective root identity permits the change.
    if unsafe { setresgid(real, effective, saved) } < 0 {
        return Err(format!("setresgid: errno {}", libc_errno()));
    }
    // SAFETY: scalar ids; the effective root identity permits the change.
    if unsafe { setresuid(real, effective, saved) } < 0 {
        return Err(format!("setresuid: errno {}", libc_errno()));
    }
    Ok(())
}

fn expect_access(path: &str, mode: c_int, expected: bool, label: &str) -> Result<(), String> {
    let result = with_path(path, |pointer| {
        // SAFETY: the pointer names a NUL-terminated path in this process.
        unsafe { access(pointer, mode) }
    });
    expect_result(result, expected, label)
}

fn expect_faccessat(
    path: &str,
    mode: c_int,
    flags: c_int,
    expected: bool,
    label: &str,
) -> Result<(), String> {
    let result = with_path(path, |pointer| {
        // SAFETY: the pointer names a NUL-terminated path in this process.
        unsafe { faccessat(AT_FDCWD, pointer, mode, flags) }
    });
    expect_result(result, expected, label)
}

fn expect_result(result: c_int, expected: bool, label: &str) -> Result<(), String> {
    if (result == 0) == expected {
        Ok(())
    } else {
        Err(format!(
            "{label}: access returned {result} errno {}",
            libc_errno()
        ))
    }
}

fn with_path<T>(path: &str, run: impl FnOnce(*const c_char) -> T) -> T {
    let mut buffer = [0u8; 128];
    let bytes = path.as_bytes();
    buffer[..bytes.len()].copy_from_slice(bytes);
    run(buffer.as_ptr().cast())
}

fn libc_errno() -> c_int {
    // SAFETY: `__errno_location` returns this thread's writable errno slot.
    unsafe { *__errno_location() }
}
