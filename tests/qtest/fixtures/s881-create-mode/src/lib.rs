// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S881 creation-mode qtest fixture: an explicit `0000` survives the IPC open.
//!
//! R01 creates a file through the public libc `open(2)` entry with mode `0000` under umask
//! `022`, then checks the inode mode from this process and from a second process.
//! R02 creates through the mode-less runtime caller (`raven_rt::fs::open`), which owns the
//! documented `0666` legacy default, and checks the masked `0644` result.

#![no_std]
#![allow(unsafe_code)] // libc C entry points; every call follows the C contract.

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

use core::ffi::{c_char, c_int};

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{O_CREAT as LIBC_O_CREAT, O_WRONLY};
use raven_proto_fs::{O_CREAT, O_RDONLY, O_RDWR as RAW_RDWR};
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{RtSys, SpawnOptions, spawn};

const DIRECTORY: &str = "/tmp/s881-create-mode";
const ZERO_FILE: &str = "/tmp/s881-create-mode/zero";
const DEFAULT_FILE: &str = "/tmp/s881-create-mode/default";
const RESULT: &str = "/tmp/s881-create-mode/result";
const MASK: u32 = 0o022;
/// The legacy default a mode-less caller supplies for a create.
const LEGACY_DEFAULT: u32 = 0o666;

const ZERO_PATH: &[u8] = b"/tmp/s881-create-mode/zero\0";

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, mode: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn umask(mask: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
}

/// `/init` entry.
pub fn init_main() -> i32 {
    match run() {
        Ok(()) => {
            println!("s881-create-mode: ok");
            0
        }
        Err(message) => {
            println!("s881-create-mode: fail {message}");
            1
        }
    }
}

/// `/child` entry: report the mode a second process observes for `path`.
pub fn child_main(args: &raven_rt::Args) -> i32 {
    let mode = args.get(1).unwrap_or("none");
    let path = args.get(2).unwrap_or("none");
    if mode != "stat" {
        println!("s881-create-mode-child: fail unknown mode {mode}");
        return 1;
    }
    match created_mode(path) {
        Ok(mode) => match write_text(RESULT, &format!("mode={mode:04o}")) {
            Ok(()) => 0,
            Err(message) => {
                println!("s881-create-mode-child: fail {message}");
                1
            }
        },
        Err(message) => {
            println!("s881-create-mode-child: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let initfs = start_services()?;
    setup()?;
    explicit_zero_mode_is_preserved_on_create(&initfs)?;
    println!("s881-create-mode: r01 ok");
    omitted_mode_default_stays_at_the_legacy_caller()?;
    println!("s881-create-mode: r02 ok");
    Ok(())
}

/// R01: mode `0000` reaches the create as zero, stays zero through the caller's mask, and a
/// second process reads the same mode.
fn explicit_zero_mode_is_preserved_on_create(initfs: &Initfs<'_>) -> Result<(), String> {
    clear(ZERO_FILE);
    let fd = libc_create(ZERO_PATH, 0o000)?;
    libc_close(fd)?;
    let created = created_mode(ZERO_FILE)?;
    if created != 0o0000 {
        return Err(format!("created mode {created:04o}, expected 0000"));
    }
    let child = spawn_child(initfs, "stat", ZERO_FILE)?;
    wait_child(child)?;
    let observed = wait_for(RESULT, "mode=")?;
    if observed.trim() != "mode=0000" {
        return Err(format!("second process mode '{}', expected mode=0000", observed.trim()));
    }
    Ok(())
}

/// R02: the mode-less caller owns the documented default; the kernel does not invent one.
fn omitted_mode_default_stays_at_the_legacy_caller() -> Result<(), String> {
    clear(DEFAULT_FILE);
    let mut file = fs::open(&scheme(DEFAULT_FILE), RAW_RDWR | O_CREAT)
        .map_err(|error| format!("create {DEFAULT_FILE}: {}", error.description()))?;
    file.write(b"x")
        .map_err(|error| format!("write {DEFAULT_FILE}: {}", error.description()))?;
    file.close()
        .map_err(|error| format!("close {DEFAULT_FILE}: {}", error.description()))?;
    let expected = LEGACY_DEFAULT & !MASK;
    let created = created_mode(DEFAULT_FILE)?;
    if created != expected {
        return Err(format!("default mode {created:04o}, expected {expected:04o}"));
    }
    Ok(())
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
    println!("s881-create-mode: services ok");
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
    // SAFETY: umask takes one scalar and has no pointer.
    let _ = unsafe { umask(MASK as c_int) };
    clear(ZERO_FILE);
    clear(DEFAULT_FILE);
    clear(RESULT);
    Ok(())
}

fn libc_create(path: &[u8], mode: u32) -> Result<c_int, String> {
    // SAFETY: `path` is NUL terminated and the libc open contract takes three arguments.
    let fd = unsafe {
        open(
            path.as_ptr().cast(),
            O_WRONLY | LIBC_O_CREAT,
            c_int::try_from(mode).map_err(|_| "mode out of range".to_string())?,
        )
    };
    if fd < 0 {
        return Err(format!("libc open: errno {}", libc_errno()));
    }
    Ok(fd)
}

fn libc_close(fd: c_int) -> Result<(), String> {
    // SAFETY: fd came from the libc open above.
    let result = unsafe { close(fd) };
    if result < 0 {
        return Err(format!("libc close: errno {}", libc_errno()));
    }
    Ok(())
}

fn libc_errno() -> i32 {
    // SAFETY: libc returns the calling thread's errno slot.
    unsafe { *__errno_location() }
}

fn created_mode(path: &str) -> Result<u32, String> {
    let stat = fs::stat(&scheme(path)).map_err(|error| format!("stat {path}: {}", error.description()))?;
    Ok(stat.mode & 0o7777)
}

fn spawn_child(initfs: &Initfs<'_>, mode: &str, path: &str) -> Result<raven_abi::types::Handle, String> {
    let arguments = ["s881-create-mode-child", mode, path];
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
    let _ = fs::unlink(&scheme(path));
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
