// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S1012 shared writable file mapping rights.
//!
//! Starts initfsd, ramfsd and vfsd, then drives the public libc `open`/`mmap`/`mprotect`
//! entries over the real kernel. A shared writable view of a read-only open must fail with
//! `EACCES` at admission; a private writable view is copy-on-write and stays allowed; a shared
//! view of a writable open may write and later gain `WRITE` through `mprotect`.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // libc C entry points and fixture buffers; every call follows the C contract.

use core::ffi::{c_char, c_int, c_void};

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{O_CREAT, O_RDONLY, O_RDWR, O_TRUNC};
use raven_libc_abi::mman;
use raven_libc_sys::sys;
use raven_proto_fs::OpenFlags;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};

entry!(main);

const PATH: &[u8] = b"/tmp/mmap-rights.dat\0";
const PAGE: usize = 4096;
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;
const MARK: u8 = 0x5a;

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn write(fd: c_int, buffer: *const c_void, count: usize) -> isize;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn mprotect(addr: *mut c_void, len: usize, protection: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
}

fn errno() -> i32 {
    // SAFETY: libc publishes the current thread's errno through this pointer.
    unsafe { *__errno_location() }
}

fn open_file(flags: i32) -> Result<c_int, &'static str> {
    // SAFETY: the path is NUL-terminated and the flags are the public libc values.
    let fd = unsafe { open(PATH.as_ptr().cast(), flags, 0o644 as c_int) };
    if fd < 0 {
        Err("open")
    } else {
        Ok(fd)
    }
}

fn close_file(fd: c_int) {
    // SAFETY: the descriptor was returned by this fixture's open.
    let _ = unsafe { close(fd) };
}

fn map(len: usize, protection: i32, flags: i32, fd: c_int) -> Result<*mut c_void, &'static str> {
    // SAFETY: the kernel validates the descriptor, range and protection bits.
    let address = unsafe { mmap(core::ptr::null_mut(), len, protection, flags, fd, 0) };
    if address == MAP_FAILED {
        Err("mmap")
    } else {
        Ok(address)
    }
}

fn unmap(address: *mut c_void, len: usize) -> Result<(), &'static str> {
    // SAFETY: the range was mapped by this fixture.
    if unsafe { munmap(address, len) } == 0 {
        Ok(())
    } else {
        Err("munmap")
    }
}

fn run() -> Result<(), &'static str> {
    start_services()?;
    println!("mmap-rights: services ok");

    let writer = open_file((O_RDWR | O_CREAT | O_TRUNC) as i32)?;
    let page = [0u8; PAGE];
    // SAFETY: the buffer is the fixture's page-sized zero array.
    if unsafe { write(writer, page.as_ptr().cast(), PAGE) } != PAGE as isize {
        return Err("write backing file");
    }
    close_file(writer);

    let read_only = open_file(O_RDONLY as i32)?;
    if map(
        PAGE,
        mman::PROT_READ | mman::PROT_WRITE,
        mman::MAP_SHARED,
        read_only,
    )
    .is_ok()
    {
        return Err("shared writable mapping of a read-only open succeeded");
    }
    if errno() != i32::from(Errno::EACCES.0) {
        return Err("shared writable read-only errno");
    }
    println!("mmap-rights: shared-write-readonly-denied ok");

    let private = map(
        PAGE,
        mman::PROT_READ | mman::PROT_WRITE,
        mman::MAP_PRIVATE,
        read_only,
    )?;
    // SAFETY: the private mapping is writable by the request above.
    unsafe { core::ptr::write_volatile(private.cast::<u8>(), MARK) };
    // SAFETY: the same private page is readable.
    if unsafe { core::ptr::read_volatile(private.cast::<u8>()) } != MARK {
        return Err("private copy-on-write write");
    }
    unmap(private, PAGE)?;
    println!("mmap-rights: private-write-readonly-allowed ok");

    // VF-16: a private fixed file replacement is one kernel commit. The old private MARK must
    // not survive; the new mapping is the file page (zero) and stays writable.
    const FIXED_BASE: usize = 0x6200_0000;
    let first = unsafe {
        mmap(
            FIXED_BASE as *mut c_void,
            PAGE,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            read_only,
            0,
        )
    };
    if first != FIXED_BASE as *mut c_void {
        return Err("fixed first mapping");
    }
    // SAFETY: the fixed private mapping is writable by the request above.
    unsafe { core::ptr::write_volatile(FIXED_BASE as *mut u8, 0xAB) };
    let second = unsafe {
        mmap(
            FIXED_BASE as *mut c_void,
            PAGE,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            read_only,
            0,
        )
    };
    if second != FIXED_BASE as *mut c_void {
        return Err("fixed file replacement");
    }
    // SAFETY: the replacement maps the file's zero page readable.
    if unsafe { core::ptr::read_volatile(FIXED_BASE as *const u8) } != 0 {
        return Err("replacement kept the old private byte");
    }
    // SAFETY: the replacement is private writable by the request above.
    unsafe { core::ptr::write_volatile(FIXED_BASE as *mut u8, 0xCD) };
    // SAFETY: the same replacement page is readable.
    if unsafe { core::ptr::read_volatile(FIXED_BASE as *const u8) } != 0xCD {
        return Err("replacement private write");
    }
    unmap(FIXED_BASE as *mut c_void, PAGE)?;
    println!("mmap-rights: fixed-file-replace ok");

    let shared_read = map(PAGE, mman::PROT_READ, mman::MAP_SHARED, read_only)?;
    // SAFETY: the range was mapped shared read-only by this fixture.
    if unsafe { mprotect(shared_read, PAGE, mman::PROT_READ | mman::PROT_WRITE) } == 0 {
        return Err("shared read-only open gained WRITE through mprotect");
    }
    if errno() != i32::from(Errno::EACCES.0) {
        return Err("shared read-only mprotect errno");
    }
    unmap(shared_read, PAGE)?;
    close_file(read_only);
    println!("mmap-rights: shared-readonly-protect-denied ok");

    let writable = open_file(O_RDWR as i32)?;
    let shared_write = map(
        PAGE,
        mman::PROT_READ | mman::PROT_WRITE,
        mman::MAP_SHARED,
        writable,
    )?;
    // SAFETY: the shared mapping is writable by the request above.
    unsafe { core::ptr::write_volatile(shared_write.cast::<u8>(), MARK) };
    // Unmap forces the dirty page through the pager to the writable backing target.
    unmap(shared_write, PAGE)?;
    let reader = open_file(O_RDONLY as i32)?;
    let mut byte = [0u8; 1];
    // SAFETY: the buffer is one byte and the descriptor is open read-only.
    if unsafe { read(reader, byte.as_mut_ptr().cast(), 1) } != 1 || byte[0] != MARK {
        return Err("shared write did not reach the file");
    }
    close_file(reader);
    println!("mmap-rights: shared-write-writable-open-allowed ok");

    let shared_read = map(PAGE, mman::PROT_READ, mman::MAP_SHARED, writable)?;
    // SAFETY: the range was mapped shared read-only by this fixture over a writable open.
    if unsafe { mprotect(shared_read, PAGE, mman::PROT_READ | mman::PROT_WRITE) } != 0 {
        return Err("writable open could not gain WRITE through mprotect");
    }
    unmap(shared_read, PAGE)?;
    close_file(writable);
    println!("mmap-rights: shared-readonly-protect-allowed ok");
    Ok(())
}

fn start_services() -> Result<(), &'static str> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map")?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    for path in ["/sbin/initfsd", "/sbin/ramfsd", "/sbin/vfsd"] {
        spawn(
            &initfs,
            path,
            &SpawnOptions {
                args: &[],
                env: &[],
            },
        )
        .map_err(|_| "spawn service")?;
        let scheme = match path {
            "/sbin/initfsd" => "initfs:",
            "/sbin/ramfsd" => "ramfs:",
            _ => "file:",
        };
        wait_scheme(scheme)?;
    }
    Ok(())
}

fn wait_scheme(scheme: &str) -> Result<(), &'static str> {
    for _ in 0..3000 {
        if let Ok(handle) = sys::open(scheme.as_bytes(), u32::from(OpenFlags::READ.to_wire()), 0) {
            let _ = sys::handle_close(handle);
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err("scheme timeout")
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("mmap-rights: ok");
            0
        }
        Err(message) => {
            println!("mmap-rights: fail {message}");
            1
        }
    }
}
