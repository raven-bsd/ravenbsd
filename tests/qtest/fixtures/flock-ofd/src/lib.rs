// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S881 BSD `flock` qtest fixture: OFD ownership and last-close release.
//!
//! The fixture drives the public libc `flock(2)` entry over the `file:` scheme and checks the
//! BSD semantics required by S881: a lock belongs to the open file description, duplicated
//! descriptors share it, a duplicate close does not release it, the last close does, shared
//! holders coexist, `LOCK_UN` releases and `LOCK_NB` conflicts report `EWOULDBLOCK`.

#![no_std]
#![allow(unsafe_code)] // libc C entry points and fixture buffers; every call follows the C contract.

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

use core::ffi::{c_char, c_int};

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::O_RDWR;
use raven_libc_abi::misc::{LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN};
use raven_proto_fs::{O_CREAT, O_RDONLY, O_RDWR as RAW_RDWR};
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{RtSys, SpawnOptions, spawn};

const DIRECTORY: &str = "/tmp/flock-ofd";
const LOCKFILE: &str = "/tmp/flock-ofd/lockfile";
const RESULT: &str = "/tmp/flock-ofd/result";
const LIBC_PATH: &[u8] = b"/tmp/flock-ofd/lockfile\0";

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, mode: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn dup(fd: c_int) -> c_int;
    fn flock(fd: c_int, operation: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
}

/// `/init` entry.
pub fn init_main() -> i32 {
    match run() {
        Ok(()) => {
            println!("flock-ofd: ok");
            0
        }
        Err(message) => {
            println!("flock-ofd: fail {message}");
            1
        }
    }
}

/// `/child` entry: take the blocking exclusive lock the parent is holding, then report it.
pub fn child_main(args: &raven_rt::Args) -> i32 {
    let mode = args.get(1).unwrap_or("none");
    match run_child(mode) {
        Ok(()) => 0,
        Err(message) => {
            println!("flock-ofd-child: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let initfs = start_services()?;
    setup()?;

    conflict_and_last_close_release()?;
    println!("flock-ofd: r01 ok");
    blocking_waits_for_last_close(&initfs)?;
    println!("flock-ofd: block ok");
    shared_and_unlock()?;
    println!("flock-ofd: r02 ok");
    Ok(())
}

fn conflict_and_last_close_release() -> Result<(), String> {
    let first = libc_open()?;
    let second = libc_open()?;
    libc_flock(first, LOCK_EX | LOCK_NB).map_err(note)?;
    expect_blocked(second, "exclusive against a second description")?;
    let duplicate = libc_dup(first)?;
    libc_close(duplicate)?;
    expect_blocked(second, "exclusive after a duplicate close")?;
    libc_close(first)?;
    libc_flock(second, LOCK_EX | LOCK_NB).map_err(|error| {
        format!(
            "last close did not release the description: {}",
            error.description()
        )
    })?;
    libc_close(second)
}

fn blocking_waits_for_last_close(initfs: &Initfs<'_>) -> Result<(), String> {
    let fd = libc_open()?;
    libc_flock(fd, LOCK_EX | LOCK_NB).map_err(note)?;
    clear(RESULT);
    let child = spawn_child(initfs, "hold-block")?;
    wait_for(RESULT, "waiting")?;
    libc_close(fd)?;
    wait_for(RESULT, "acquired")?;
    wait_child(child)
}

fn shared_and_unlock() -> Result<(), String> {
    let first = libc_open()?;
    let second = libc_open()?;
    libc_flock(first, LOCK_SH).map_err(note)?;
    libc_flock(second, LOCK_SH).map_err(note)?;
    expect_blocked(first, "exclusive against a shared holder")?;
    libc_flock(first, LOCK_UN).map_err(note)?;
    libc_flock(second, LOCK_UN).map_err(note)?;
    libc_flock(first, LOCK_EX | LOCK_NB)
        .map_err(|error| format!("exclusive after LOCK_UN: {}", error.description()))?;
    libc_close(first)?;
    libc_close(second)
}

fn run_child(mode: &str) -> Result<(), String> {
    match mode {
        "hold-block" => {
            let fd = libc_open()?;
            write_text(RESULT, "waiting")?;
            libc_flock(fd, LOCK_EX)
                .map_err(|error| format!("blocking flock: {}", error.description()))?;
            write_text(RESULT, "acquired")?;
            libc_close(fd)
        }
        other => Err(format!("unknown mode {other}")),
    }
}

fn start_services() -> Result<Initfs<'static>, String> {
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
        .map_err(|_| format!("spawn {path}"))?;
        wait_scheme(scheme)?;
    }
    println!("flock-ofd: services ok");
    Ok(initfs)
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
    match fs::mkdir(DIRECTORY, 0o755) {
        Ok(()) | Err(Errno::EEXIST) => {}
        Err(error) => return Err(format!("mkdir root: {}", error.description())),
    }
    let mut file = fs::open(&scheme(LOCKFILE), RAW_RDWR | O_CREAT)
        .map_err(|error| format!("create lockfile: {}", error.description()))?;
    file.write(&[0u8; 100])
        .map_err(|error| format!("write lockfile: {}", error.description()))?;
    file.close()
        .map_err(|error| format!("close lockfile: {}", error.description()))?;
    clear(RESULT);
    Ok(())
}

fn expect_blocked(fd: c_int, context: &str) -> Result<(), String> {
    match libc_flock(fd, LOCK_EX | LOCK_NB) {
        Err(Errno::EWOULDBLOCK) => Ok(()),
        Err(error) => Err(format!("{context}: {}", error.description())),
        Ok(()) => Err(format!("{context}: lock granted")),
    }
}

fn libc_open() -> Result<c_int, String> {
    // SAFETY: LIBC_PATH is NUL terminated and the libc open contract takes three arguments.
    let fd = unsafe { open(LIBC_PATH.as_ptr().cast(), O_RDWR, 0) };
    if fd < 0 {
        return Err(format!("libc open: errno {}", libc_errno()));
    }
    Ok(fd)
}

fn libc_dup(fd: c_int) -> Result<c_int, String> {
    // SAFETY: fd came from the libc open above.
    let duplicate = unsafe { dup(fd) };
    if duplicate < 0 {
        return Err(format!("libc dup: errno {}", libc_errno()));
    }
    Ok(duplicate)
}

fn libc_close(fd: c_int) -> Result<(), String> {
    // SAFETY: fd came from the libc open or dup above.
    let result = unsafe { close(fd) };
    if result < 0 {
        return Err(format!("libc close: errno {}", libc_errno()));
    }
    Ok(())
}

fn libc_flock(fd: c_int, operation: c_int) -> Result<(), Errno> {
    // SAFETY: fd is a live libc descriptor; flock validates the descriptor in the kernel.
    let result = unsafe { flock(fd, operation) };
    if result < 0 {
        let code = u16::try_from(libc_errno()).unwrap_or(Errno::EIO.0);
        return Err(Errno(code));
    }
    Ok(())
}

fn note(error: Errno) -> String {
    error.description().to_string()
}

fn libc_errno() -> i32 {
    // SAFETY: libc returns the calling thread's errno slot.
    unsafe { *__errno_location() }
}

fn spawn_child(initfs: &Initfs<'_>, mode: &str) -> Result<raven_abi::types::Handle, String> {
    let arguments = ["flock-ofd-child", mode];
    spawn(
        initfs,
        "/child",
        &SpawnOptions {
            args: &arguments,
            env: &[],
        },
    )
    .map_err(|_| format!("spawn child {mode}"))
}

fn wait_child(handle: raven_abi::types::Handle) -> Result<(), String> {
    let mut code = 0i32;
    RtSys
        .proc_wait(handle, &mut code)
        .map_err(|error| format!("wait child: {}", error.description()))?;
    if code != 0 {
        return Err(format!("child exited {code}"));
    }
    Ok(())
}

fn wait_for(path: &str, prefix: &str) -> Result<String, String> {
    for _ in 0..1000 {
        if let Ok(data) = fs::read_to_vec(&scheme(path)) {
            let text = String::from_utf8_lossy(&data).to_string();
            if text.starts_with(prefix) {
                return Ok(text);
            }
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("{path} did not report {prefix}"))
}

fn clear(path: &str) {
    let _ = fs::unlink(path);
}

fn write_text(path: &str, text: &str) -> Result<(), String> {
    clear(path);
    let mut file = fs::open(&scheme(path), RAW_RDWR | O_CREAT)
        .map_err(|error| format!("open {path}: {}", error.description()))?;
    file.write(text.as_bytes())
        .map_err(|error| format!("write {path}: {}", error.description()))?;
    file.close()
        .map_err(|error| format!("close {path}: {}", error.description()))
}

fn scheme(path: &str) -> String {
    format!("file:{path}")
}
