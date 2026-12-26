// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S881 native `utmp` writer qtest fixture: a real locked record update.
//!
//! The fixture drives the public libc `utmpname`/`pututline`/`getutent` entries over the
//! `file:` scheme. R01 writes a record in the parent and reads it back from a second
//! process. R02 holds the BSD file lock from a separate open file description and shows
//! that the native writer blocks until that description is closed.

#![no_std]
#![allow(unsafe_code)] // libc C entry points and fixture buffers; every call follows the C contract.

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

use core::ffi::{c_char, c_int, c_void};

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::O_RDWR;
use raven_libc_abi::misc::{LOCK_EX, LOCK_NB};
use raven_libc_compat::utmpx::{copy_field, Utmp, Utmpx, USER_PROCESS};
use raven_proto_fs::{O_CREAT, O_RDWR as RAW_RDWR};
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{RtSys, SpawnOptions, spawn};

const DIRECTORY: &str = "/tmp/s881-utmp";
const UTMP_PATH: &str = "/tmp/s881-utmp/utmp";
const UTMPX_PATH: &str = "/tmp/s881-utmp/utmpx";
const RESULT: &str = "/tmp/s881-utmp/result";
const LIBC_UTMP_PATH: &[u8] = b"/tmp/s881-utmp/utmp\0";
const LIBC_UTMPX_PATH: &[u8] = b"/tmp/s881-utmp/utmpx\0";

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, mode: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn flock(fd: c_int, operation: c_int) -> c_int;
    fn utmpname(file: *const c_char) -> c_int;
    fn utmpxname(file: *const c_char) -> c_int;
    fn setutent();
    fn endutent();
    fn getutent() -> *mut c_void;
    fn pututline(line: *const c_void) -> *mut c_void;
    fn setutxent();
    fn endutxent();
    fn getutxent() -> *mut c_void;
    fn pututxline(line: *const c_void) -> *mut c_void;
    fn __errno_location() -> *mut c_int;
}

/// `/init` entry.
pub fn init_main() -> i32 {
    match run() {
        Ok(()) => {
            println!("s881-utmp: ok");
            0
        }
        Err(message) => {
            println!("s881-utmp: fail {message}");
            1
        }
    }
}

/// `/child` entry: read the committed record, or write one while the parent holds the lock.
pub fn child_main(args: &raven_rt::Args) -> i32 {
    let mode = args.get(1).unwrap_or("none");
    match run_child(mode) {
        Ok(()) => 0,
        Err(message) => {
            println!("s881-utmp-child: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let initfs = start_services()?;
    setup()?;
    commit_and_read(&initfs)?;
    println!("s881-utmp: r01 ok");
    extended_commit_and_read(&initfs)?;
    println!("s881-utmp: r01x ok");
    blocked_writer_waits_for_close(&initfs)?;
    println!("s881-utmp: r02 ok");
    Ok(())
}

fn commit_and_read(initfs: &Initfs<'_>) -> Result<(), String> {
    let record = user_record(b"ttyv0", *b"t0\0\0", b"alice", 4242);
    write_record(&record)?;
    clear(RESULT);
    let child = spawn_child(initfs, "read")?;
    wait_child(child)?;
    let text = read_text(RESULT)?;
    if text != "alice ttyv0 7" {
        return Err(format!("child read back `{text}`"));
    }
    Ok(())
}

fn extended_commit_and_read(initfs: &Initfs<'_>) -> Result<(), String> {
    let record = user_record_x(b"ttyv2", *b"x0\0\0", b"carol", 4444);
    write_record_x(&record)?;
    clear(RESULT);
    let child = spawn_child(initfs, "readx")?;
    wait_child(child)?;
    let text = read_text(RESULT)?;
    if text != "carol ttyv2 7" {
        return Err(format!("child read back `{text}`"));
    }
    Ok(())
}

fn blocked_writer_waits_for_close(initfs: &Initfs<'_>) -> Result<(), String> {
    let fd = libc_open(UTMP_PATH)?;
    libc_flock(fd, LOCK_EX | LOCK_NB)?;
    clear(RESULT);
    let child = spawn_child(initfs, "write")?;
    wait_for(RESULT, "waiting")?;

    // The child writes `waiting` before pututline, so a writer that ignores the lock
    // publishes `acquired` while this description still holds it.
    for _ in 0..30 {
        let _ = raven_rt::nanosleep(10_000_000);
    }
    let text = read_text(RESULT)?;
    if text.starts_with("acquired") || text.starts_with("fail") {
        libc_close(fd)?;
        wait_child(child)?;
        return Err(format!("native writer did not block under the held lock: `{text}`"));
    }

    libc_close(fd)?;
    wait_for(RESULT, "acquired")?;
    wait_child(child)?;

    if !find_user(b"bob")? {
        return Err("child write was not readable after the lock close".to_string());
    }
    Ok(())
}

fn run_child(mode: &str) -> Result<(), String> {
    match mode {
        "read" => {
            select_database()?;
            // SAFETY: setutent rewinds the process utmp stream.
            unsafe { setutent() };
            // SAFETY: getutent returns a pointer to libc's static record slot.
            let pointer = unsafe { getutent() };
            if pointer.is_null() {
                return Err(format!("getutent: errno {}", libc_errno()));
            }
            // SAFETY: the non-null pointer addresses the shipped `struct utmp`.
            let record = unsafe { &*pointer.cast::<Utmp>() };
            let text = format!(
                "{} {} {}",
                field(&record.ut_user),
                field(&record.ut_line),
                record.ut_type
            );
            // SAFETY: endutent closes the process utmp stream.
            unsafe { endutent() };
            write_text(RESULT, &text)
        }
        "readx" => {
            select_database_x()?;
            // SAFETY: setutxent rewinds the process utmpx stream.
            unsafe { setutxent() };
            // SAFETY: getutxent returns a pointer to libc's static record slot.
            let pointer = unsafe { getutxent() };
            if pointer.is_null() {
                return Err(format!("getutxent: errno {}", libc_errno()));
            }
            // SAFETY: the non-null pointer addresses the shipped `struct utmpx`.
            let record = unsafe { &*pointer.cast::<Utmpx>() };
            let text = format!(
                "{} {} {}",
                field(&record.ut_user),
                field(&record.ut_line),
                record.ut_type
            );
            // SAFETY: endutxent closes the process utmpx stream.
            unsafe { endutxent() };
            write_text(RESULT, &text)
        }
        "write" => {
            select_database()?;
            write_text(RESULT, "waiting")?;
            let record = user_record(b"ttyv1", *b"b0\0\0", b"bob", 4343);
            let pointer = libc_pututline(&record);
            if pointer.is_null() {
                let code = libc_errno();
                write_text(RESULT, &format!("fail errno {code}"))?;
                return Err(format!("pututline: errno {code}"));
            }
            write_text(RESULT, "acquired")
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
    println!("s881-utmp: services ok");
    Ok(initfs)
}

fn wait_scheme(scheme: &str) -> Result<(), String> {
    for _ in 0..3000 {
        if fs::open(scheme, raven_proto_fs::O_RDONLY).is_ok() {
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
    // The writer creates a missing database, and R02 needs the file before it opens it.
    let file = fs::open(&scheme(UTMP_PATH), RAW_RDWR | O_CREAT)
        .map_err(|error| format!("create utmp: {}", error.description()))?;
    file.close()
        .map_err(|error| format!("close utmp: {}", error.description()))?;
    let file = fs::open(&scheme(UTMPX_PATH), RAW_RDWR | O_CREAT)
        .map_err(|error| format!("create utmpx: {}", error.description()))?;
    file.close()
        .map_err(|error| format!("close utmpx: {}", error.description()))?;
    clear(RESULT);
    Ok(())
}

fn user_record(line: &[u8], id: [u8; 4], user: &[u8], pid: i32) -> Utmp {
    let mut record = Utmp::with_type(USER_PROCESS);
    copy_field(&mut record.ut_line, line);
    record.ut_id = id;
    copy_field(&mut record.ut_user, user);
    record.ut_pid = pid;
    record
}

fn user_record_x(line: &[u8], id: [u8; 4], user: &[u8], pid: i32) -> Utmpx {
    let mut record = Utmpx::with_type(USER_PROCESS);
    copy_field(&mut record.ut_line, line);
    record.ut_id = id;
    copy_field(&mut record.ut_user, user);
    record.ut_pid = pid;
    record
}

fn select_database() -> Result<(), String> {
    // SAFETY: LIBC_UTMP_PATH is NUL terminated and stays alive for the call.
    let selected = unsafe { utmpname(LIBC_UTMP_PATH.as_ptr().cast()) };
    if selected != 1 {
        return Err(format!("utmpname: errno {}", libc_errno()));
    }
    Ok(())
}

fn write_record(record: &Utmp) -> Result<(), String> {
    select_database()?;
    let pointer = libc_pututline(record);
    if pointer.is_null() {
        return Err(format!("pututline: errno {}", libc_errno()));
    }
    Ok(())
}

fn libc_pututline(record: &Utmp) -> *mut c_void {
    // SAFETY: `record` is the shipped `struct utmp` layout and lives for the call.
    unsafe { pututline(record as *const Utmp as *const c_void) }
}

fn select_database_x() -> Result<(), String> {
    // SAFETY: LIBC_UTMPX_PATH is NUL terminated and stays alive for the call.
    let selected = unsafe { utmpxname(LIBC_UTMPX_PATH.as_ptr().cast()) };
    if selected != 1 {
        return Err(format!("utmpxname: errno {}", libc_errno()));
    }
    Ok(())
}

fn write_record_x(record: &Utmpx) -> Result<(), String> {
    select_database_x()?;
    // SAFETY: `record` is the shipped `struct utmpx` layout and lives for the call.
    let pointer = unsafe { pututxline(record as *const Utmpx as *const c_void) };
    if pointer.is_null() {
        return Err(format!("pututxline: errno {}", libc_errno()));
    }
    Ok(())
}

fn find_user(user: &[u8]) -> Result<bool, String> {
    // SAFETY: setutent rewinds the process utmp stream.
    unsafe { setutent() };
    loop {
        // SAFETY: getutent returns a pointer to libc's static record slot.
        let pointer = unsafe { getutent() };
        if pointer.is_null() {
            break;
        }
        // SAFETY: the non-null pointer addresses the shipped `struct utmp`.
        let record = unsafe { &*pointer.cast::<Utmp>() };
        if field(&record.ut_user).as_bytes() == user {
            // SAFETY: endutent closes the process utmp stream.
            unsafe { endutent() };
            return Ok(true);
        }
    }
    // SAFETY: endutent closes the process utmp stream.
    unsafe { endutent() };
    Ok(false)
}

fn field(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).to_string()
}

fn libc_open(path: &str) -> Result<c_int, String> {
    let mut name = [0 as c_char; 128];
    for (slot, byte) in name.iter_mut().zip(path.as_bytes()) {
        *slot = *byte as c_char;
    }
    // SAFETY: `name` is NUL terminated by the zeroed buffer.
    let fd = unsafe { open(name.as_ptr(), O_RDWR, 0) };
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

fn libc_flock(fd: c_int, operation: c_int) -> Result<(), String> {
    // SAFETY: fd is a live libc descriptor; flock validates the descriptor in the kernel.
    let result = unsafe { flock(fd, operation) };
    if result < 0 {
        return Err(format!("libc flock: errno {}", libc_errno()));
    }
    Ok(())
}

fn libc_errno() -> i32 {
    // SAFETY: libc returns the calling thread's errno slot.
    unsafe { *__errno_location() }
}

fn spawn_child(initfs: &Initfs<'_>, mode: &str) -> Result<raven_abi::types::Handle, String> {
    let arguments = ["s881-utmp-child", mode];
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

fn read_text(path: &str) -> Result<String, String> {
    let data = fs::read_to_vec(&scheme(path)).map_err(|error| format!("read {path}: {}", error.description()))?;
    Ok(String::from_utf8_lossy(&data).to_string())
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
