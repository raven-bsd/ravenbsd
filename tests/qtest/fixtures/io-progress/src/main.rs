// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VF11 end-to-end committed I/O progress.
//!
//! Starts the real `initfs:`/`ramfs:`/`ufs:`/`file:` services and a controlled legacy provider,
//! then checks exact requested lengths and cursor positions on UFS, the committed prefix of a
//! legacy read/write that fails after one window, no provider operation for zero bytes, and the
//! unaligned exact-maximum rejection.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::alloc::{Layout, alloc, dealloc};
use alloc::format;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec;

use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{O_CREAT, O_RDONLY, O_RDWR, O_TRUNC};
use raven_libc_platform::{Platform, RealSys};
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_scheme::Client;

entry!(main);

const PAGE: usize = 4096;
const MAX_TRANSFER: usize = 4 * 1024 * 1024;
const UFS_PATH: &[u8] = b"/ufs/progress.bin";
const SEEK_CUR: i32 = 1;

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("io-progress: ok");
            0
        }
        Err(message) => {
            println!("io-progress: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    start_services()?;
    println!("io-progress: services ok");

    mount_provider("/fail", "iofail:")?;
    let platform = Platform::new(RealSys);
    ufs_lengths(&platform)?;
    ufs_cursor(&platform)?;
    legacy_read_prefix(&platform)?;
    legacy_write_prefix(&platform)?;
    zero_bytes(&platform)?;
    unaligned_max(&platform)?;
    Ok(())
}

fn start_services() -> Result<(), String> {
    let image =
        raven_rt::map_initfs().map_err(|error| format!("initfs map: {}", error.description()))?;
    let initfs = Initfs::parse(image).map_err(|error| format!("initfs parse: {error:?}"))?;
    for path in ["/usr/libexec/initfsd", "/usr/libexec/ramfsd"] {
        spawn_service(&initfs, path)?;
    }
    wait_scheme("initfs:")?;
    wait_scheme("ramfs:")?;
    spawn_service(&initfs, "/usr/libexec/blockd")?;
    wait_scheme("block:")?;
    spawn_service(&initfs, "/usr/libexec/fsd-ufs")?;
    wait_scheme("ufs:")?;
    spawn_service(&initfs, "/usr/libexec/iofail")?;
    wait_scheme("iofail:")?;
    spawn_service_env(&initfs, "/usr/libexec/vfsd", &[])?;
    wait_scheme("file:")?;
    Ok(())
}

/// Spawn one initfs program, waiting for the kernel's entropy pool to qualify.
///
/// The kernel refuses `AT_RANDOM` until a qualified seed exists; polling the spawn is the
/// readiness query for that pool, with a bounded wait.
fn spawn_service(initfs: &Initfs<'_>, path: &str) -> Result<(), String> {
    spawn_service_env(initfs, path, &[])
}

fn spawn_service_env(initfs: &Initfs<'_>, path: &str, env: &[&str]) -> Result<(), String> {
    for _ in 0..600 {
        match spawn(
            initfs,
            path,
            &SpawnOptions {
                args: &[],
                env,
            },
        ) {
            Ok(_) => return Ok(()),
            Err(SpawnError::Sys(Errno::EAGAIN)) => {
                let _ = raven_rt::nanosleep(10_000_000);
            }
            Err(error) => return Err(format!("spawn {path}: {error:?}")),
        }
    }
    Err(format!("spawn {path}: entropy timeout"))
}

fn wait_scheme(scheme: &str) -> Result<(), String> {
    let client = Client::new();
    for _ in 0..6000 {
        if client.open(scheme, 1).is_ok() {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("scheme {scheme} timeout"))
}

fn mount_provider(path: &str, scheme: &str) -> Result<(), String> {
    fs::mount(path, scheme).map_err(|error| format!("mount {path}: {}", error.description()))
}

fn ufs_lengths(platform: &Platform<RealSys>) -> Result<(), String> {
    let _ = platform.unlink(UFS_PATH);
    let fd = platform
        .open(UFS_PATH, (O_RDWR | O_CREAT | O_TRUNC) as u32, 0o644)
        .map_err(|error| format!("open ufs: {}", error.description()))?;
    for length in [0usize, 1, 4096, 65_536, 65_537, MAX_TRANSFER] {
        if length == MAX_TRANSFER {
            ufs_max_transfer(platform, fd)?;
        } else {
            let pattern = vec![(length as u8) ^ 0xa5; length];
            let written = platform
                .pwrite(fd, &pattern, 0)
                .map_err(|error| format!("pwrite {length}: {}", error.description()))?;
            if written != length {
                return Err(format!("pwrite {length} returned {written}"));
            }
            let mut readback = vec![0u8; length];
            let read = platform
                .pread(fd, &mut readback, 0)
                .map_err(|error| format!("pread {length}: {}", error.description()))?;
            if read != length {
                return Err(format!("pread {length} returned {read}"));
            }
            if readback != pattern {
                return Err(format!("pattern {length} changed"));
            }
        }
        println!("io-progress: ufs length={length} ok");
    }
    let _ = platform.close(fd);
    Ok(())
}

fn ufs_max_transfer(platform: &Platform<RealSys>, fd: i32) -> Result<(), String> {
    let byte = (MAX_TRANSFER as u8) ^ 0xa5;
    let mut pattern = Aligned::new(MAX_TRANSFER)?;
    pattern.as_mut_slice(MAX_TRANSFER).fill(byte);
    let written = platform
        .pwrite(fd, pattern.as_mut_slice(MAX_TRANSFER), 0)
        .map_err(|error| format!("pwrite max: {}", error.description()))?;
    if written != MAX_TRANSFER {
        return Err(format!("pwrite max returned {written}"));
    }
    let mut readback = Aligned::new(MAX_TRANSFER)?;
    let read = platform
        .pread(fd, readback.as_mut_slice(MAX_TRANSFER), 0)
        .map_err(|error| format!("pread max: {}", error.description()))?;
    if read != MAX_TRANSFER {
        return Err(format!("pread max returned {read}"));
    }
    if readback.as_mut_slice(MAX_TRANSFER).iter().any(|value| *value != byte) {
        return Err(String::from("max pattern changed"));
    }
    Ok(())
}

fn ufs_cursor(platform: &Platform<RealSys>) -> Result<(), String> {
    let path = b"/ufs/cursor.bin";
    let _ = platform.unlink(path);
    let fd = platform
        .open(path, (O_RDWR | O_CREAT | O_TRUNC) as u32, 0o644)
        .map_err(|error| format!("open cursor: {}", error.description()))?;
    let data = vec![0x31u8; 65_537];
    let written = platform
        .write(fd, &data)
        .map_err(|error| format!("cursor write: {}", error.description()))?;
    if written != data.len() {
        return Err(format!("cursor write returned {written}"));
    }
    let cursor = platform
        .lseek(fd, 0, SEEK_CUR)
        .map_err(|error| format!("cursor seek: {}", error.description()))?;
    if cursor != data.len() as i64 {
        return Err(format!("cursor {cursor}, expected {}", data.len()));
    }
    platform
        .pwrite(fd, b"Z", 5)
        .map_err(|error| format!("positional write: {}", error.description()))?;
    let after = platform
        .lseek(fd, 0, SEEK_CUR)
        .map_err(|error| format!("cursor reseek: {}", error.description()))?;
    if after != cursor {
        return Err(format!("pwrite moved cursor to {after}"));
    }
    platform
        .lseek(fd, 0, 0)
        .map_err(|error| format!("rewind: {}", error.description()))?;
    let mut readback = vec![0u8; data.len()];
    let read = platform
        .read(fd, &mut readback)
        .map_err(|error| format!("cursor read: {}", error.description()))?;
    if read != data.len() || readback[5] != b'Z' {
        return Err(format!("cursor read {read} byte5={}", readback[5]));
    }
    let _ = platform.close(fd);
    println!("io-progress: cursor ok");
    Ok(())
}

fn legacy_read_prefix(platform: &Platform<RealSys>) -> Result<(), String> {
    let fd = platform
        .open(b"/fail/readfail", O_RDONLY as u32, 0)
        .map_err(|error| format!("open readfail: {}", error.description()))?;
    let mut buffer = vec![0u8; 128 * 1024];
    let read = platform
        .read(fd, &mut buffer)
        .map_err(|error| format!("prefix read: {}", error.description()))?;
    if read != 65_536 {
        return Err(format!("prefix read returned {read}"));
    }
    if buffer[0] != 0x5a || buffer[65_535] != (0x5a ^ 0xff) {
        return Err(String::from("prefix read sentinel"));
    }
    let cursor = platform
        .lseek(fd, 0, SEEK_CUR)
        .map_err(|error| format!("prefix seek: {}", error.description()))?;
    if cursor != 65_536 {
        return Err(format!("prefix cursor {cursor}"));
    }
    let _ = platform.close(fd);
    println!("io-progress: legacy read prefix={read} ok");
    Ok(())
}

fn legacy_write_prefix(platform: &Platform<RealSys>) -> Result<(), String> {
    let fd = platform
        .open(b"/fail/writefail", O_RDWR as u32, 0)
        .map_err(|error| format!("open writefail: {}", error.description()))?;
    let buffer = vec![0x42u8; 128 * 1024];
    let written = platform
        .write(fd, &buffer)
        .map_err(|error| format!("prefix write: {}", error.description()))?;
    if written != 65_536 {
        return Err(format!("prefix write returned {written}"));
    }
    let _ = platform.close(fd);
    println!("io-progress: legacy write prefix={written} ok");
    Ok(())
}

fn read_count(platform: &Platform<RealSys>) -> Result<u64, String> {
    let fd = platform
        .open(b"/fail/count", O_RDONLY as u32, 0)
        .map_err(|error| format!("open count: {}", error.description()))?;
    let mut buffer = [0u8; 24];
    let read = platform
        .read(fd, &mut buffer)
        .map_err(|error| format!("count read: {}", error.description()))?;
    let _ = platform.close(fd);
    let text = core::str::from_utf8(&buffer[..read]).map_err(|_| "count text".to_string())?;
    text.parse::<u64>().map_err(|_| format!("count parse {text}"))
}

fn zero_bytes(platform: &Platform<RealSys>) -> Result<(), String> {
    let fd = platform
        .open(b"/fail/zero", O_RDWR as u32, 0)
        .map_err(|error| format!("open zero: {}", error.description()))?;
    let before = read_count(platform)?;
    let mut empty = [0u8; 0];
    if platform.read(fd, &mut empty).map_err(|e| e.description().to_string())? != 0 {
        return Err(String::from("zero read returned bytes"));
    }
    if platform.write(fd, &[]).map_err(|e| e.description().to_string())? != 0 {
        return Err(String::from("zero write returned bytes"));
    }
    let after = read_count(platform)?;
    if after != before {
        return Err(format!("zero byte request reached provider {before}->{after}"));
    }
    let _ = platform.close(fd);
    println!("io-progress: zero bytes no provider op ok");
    Ok(())
}

struct Aligned {
    pointer: *mut u8,
    layout: Layout,
}

impl Aligned {
    fn new(length: usize) -> Result<Self, String> {
        let layout = Layout::from_size_align(length, PAGE).map_err(|_| "layout".to_string())?;
        // SAFETY: `layout` has a non-zero size and a valid power-of-two alignment; the pointer is
        // released exactly once in `Drop` with the same layout.
        let pointer = unsafe { alloc(layout) };
        if pointer.is_null() {
            return Err(String::from("aligned allocation"));
        }
        Ok(Self { pointer, layout })
    }

    fn as_mut_slice(&mut self, length: usize) -> &mut [u8] {
        // SAFETY: the allocation is `layout.size()` bytes and `length` is at most that.
        unsafe { core::slice::from_raw_parts_mut(self.pointer, length) }
    }
}

impl Drop for Aligned {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `alloc` with this exact layout and is freed once.
        unsafe { dealloc(self.pointer, self.layout) }
    }
}

fn unaligned_max(platform: &Platform<RealSys>) -> Result<(), String> {
    let mut window = Aligned::new(MAX_TRANSFER + PAGE)?;
    window.as_mut_slice(MAX_TRANSFER + PAGE).fill(0x7e);
    let fd = platform
        .open(b"/ufs/max.bin", (O_RDWR | O_CREAT | O_TRUNC) as u32, 0o644)
        .map_err(|error| format!("open max: {}", error.description()))?;
    if platform
        .write(fd, b"keep")
        .map_err(|error| format!("max prefix: {}", error.description()))?
        != 4
    {
        return Err(String::from("max prefix write"));
    }
    let unaligned = &window.as_mut_slice(MAX_TRANSFER + PAGE)[1..1 + MAX_TRANSFER];
    let result = platform.pwrite(fd, unaligned, 0);
    let stat = platform
        .fstat(fd)
        .map_err(|error| format!("max fstat: {}", error.description()))?;
    match result {
        Err(Errno::E2BIG) => {}
        other => return Err(format!("unaligned max returned {other:?}")),
    }
    if stat.st_size != 4 {
        return Err(format!("unaligned max changed size {}", stat.st_size));
    }
    let _ = platform.close(fd);
    println!("io-progress: unaligned max E2BIG ok");
    Ok(())
}
