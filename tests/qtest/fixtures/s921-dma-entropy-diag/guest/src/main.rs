// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S921 DMA, entropy and diagnostic tail fixture.
//!
//! One guest run exercises the three paths the ticket measures:
//!
//! * an eight-page protected DMA buffer is bound to the `edu` device and closed;
//!   the kernel must reclaim the run as one batch (`vtd: reclaim ... frames=8
//!   batches=1`) after the confirmed invalidation;
//! * a bulk `GETRANDOM` of four KiB returns qualified bytes (one pool
//!   acquisition per KiB in the fixed path);
//! * two `uname` calls agree on the immutable boot record, and a bounded
//!   `KLOG_READ` returns well-formed ring records.
//!
//! The case file asserts the kernel reclaim counts, the qualified entropy
//! source and no panic/exception output.

#![no_std]
#![no_main]

use core::arch::asm;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::klog::KlogInfo;
use raven_abi::types::{Handle, prot};
use raven_abi::uname::Uname;
use raven_rt::entry;
use raven_rt::println;

entry!(main);

const PAGE: usize = 4096;
const ECAM_BUS_BYTES: u64 = 1 << 20;
const ECAM_DEVICE_STRIDE: usize = 0x8000;
const BLOB_ACPI: u32 = 1;
const BLOB_MAGIC: u32 = 0x3143_4152;
const BLOB_ENTRY: usize = 20;

const EDU_VENDOR: u16 = 0x1234;
const EDU_DEVICE: u16 = 0x11e8;
const EDU_DMA_SRC: usize = 0x80;
const EDU_DMA_DST: usize = 0x88;
const EDU_DMA_CNT: usize = 0x90;
const EDU_DMA_CMD: usize = 0x98;
const EDU_BUFFER: u32 = 0x40000;
const EDU_DMA_COUNT: u32 = 2048;
const EDU_CMD_RUN: u32 = 1;

const DMA_PAGES: u64 = 8;
const DMA_LEN: u64 = DMA_PAGES * PAGE as u64;
const DMA_MASK_BITS: u32 = 28;
const DMA_INFO_UNPROTECTED: u32 = 1;

const GETRANDOM: usize = 0x08;
const KLOG_READ: usize = 0x0E;
const GRND_NONBLOCK: usize = 1;
const RANDOM_LEN: usize = 4096;
const KLOG_LEN: usize = 8192;

#[repr(C)]
struct DmaInfo {
    bus_addr: u64,
    len: u64,
    flags: u32,
    pad: u32,
}

#[inline(always)]
unsafe fn syscall6(
    number: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let result: isize;
    // SAFETY: the caller passes valid registers for the RavenBSD ABI; the kernel validates every
    // pointer and handle.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => result,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            in("r8") a4,
            in("r9") a5,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    result
}

fn result(raw: isize) -> Result<usize, Errno> {
    if raw < 0 {
        Err(Errno(raw.unsigned_abs() as u16))
    } else {
        Ok(raw as usize)
    }
}

fn handle(raw: isize) -> Result<Handle, Errno> {
    result(raw).map(|value| Handle(u32::try_from(value).unwrap_or(0)))
}

fn boot_blob(root: Handle, kind: u32) -> Result<Handle, Errno> {
    handle(unsafe {
        syscall6(
            Syscall::BOOT_BLOB as usize,
            root.0 as usize,
            kind as usize,
            0,
            0,
            0,
            0,
        )
    })
}

fn mmio_create(root: Handle, physical: u64, len: usize) -> Result<Handle, Errno> {
    handle(unsafe {
        syscall6(
            Syscall::MMIO_CREATE as usize,
            root.0 as usize,
            physical as usize,
            len,
            0,
            0,
            0,
        )
    })
}

fn map_memory(process: Handle, object: Handle, len: usize, flags: usize) -> Result<usize, Errno> {
    result(unsafe {
        syscall6(
            Syscall::MAP as usize,
            process.0 as usize,
            object.0 as usize,
            0,
            0,
            len,
            flags,
        )
    })
}

fn dma_alloc(root: Handle, len: u64, align: u64, mask_bits: u32) -> Result<Handle, Errno> {
    handle(unsafe {
        syscall6(
            Syscall::DMA_ALLOC as usize,
            root.0 as usize,
            len as usize,
            align as usize,
            mask_bits as usize,
            0,
            0,
        )
    })
}

fn dma_info(buffer: Handle, out: &mut DmaInfo) -> Result<(), Errno> {
    result(unsafe {
        syscall6(
            Syscall::DMA_INFO as usize,
            buffer.0 as usize,
            out as *mut DmaInfo as usize,
            0,
            0,
            0,
            0,
        )
    })
    .map(|_| ())
}

fn handle_close(buffer: Handle) -> Result<(), Errno> {
    result(unsafe {
        syscall6(
            Syscall::HANDLE_CLOSE as usize,
            buffer.0 as usize,
            0,
            0,
            0,
            0,
            0,
        )
    })
    .map(|_| ())
}

fn getrandom(buffer: &mut [u8], flags: usize) -> Result<usize, Errno> {
    result(unsafe {
        syscall6(
            GETRANDOM,
            buffer.as_mut_ptr() as usize,
            buffer.len(),
            flags,
            0,
            0,
            0,
        )
    })
}

fn uname(out: &mut Uname) -> Result<(), Errno> {
    result(unsafe {
        syscall6(
            Syscall::UNAME as usize,
            out as *mut Uname as usize,
            0,
            0,
            0,
            0,
            0,
        )
    })
    .map(|_| ())
}

fn klog_read(cursor: u64, buffer: &mut [u8], info: &mut KlogInfo) -> Result<usize, Errno> {
    result(unsafe {
        syscall6(
            KLOG_READ,
            usize::try_from(cursor).unwrap_or(usize::MAX),
            buffer.as_mut_ptr() as usize,
            buffer.len(),
            info as *mut KlogInfo as usize,
            0,
            0,
        )
    })
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("s921: done");
            0
        }
        Err(message) => {
            println!("s921: {message}");
            1
        }
    }
}

fn run() -> Result<(), &'static str> {
    dma_reclaim()?;
    uname_cache()?;
    bulk_getrandom()?;
    klog_staging()?;
    Ok(())
}

/// Bind an eight-page buffer to the edu device and close it. The kernel must
/// reclaim the whole run in one batch after the confirmed invalidation.
fn dma_reclaim() -> Result<(), &'static str> {
    let root = Handle::ROOT_DEVICE;
    let edu = find_edu(root)?;

    let buffer = dma_alloc(root, DMA_LEN, PAGE as u64, DMA_MASK_BITS).map_err(|_| "dma alloc")?;
    let mut info = DmaInfo {
        bus_addr: 0,
        len: 0,
        flags: 0,
        pad: 0,
    };
    dma_info(buffer, &mut info).map_err(|_| "dma info")?;
    if info.flags & DMA_INFO_UNPROTECTED != 0 || info.pad == 0 {
        return Err("buffer is not isolated");
    }
    if info.len != DMA_LEN {
        return Err("buffer length differs");
    }
    let window = map_memory(
        Handle::SELF_PROC,
        buffer,
        DMA_LEN as usize,
        prot::READ | prot::WRITE,
    )
    .map_err(|_| "dma map")?;
    for page in 0..(DMA_LEN as usize / PAGE) {
        let base = window + page * PAGE;
        for byte in 0..PAGE {
            write_u8(base + byte, (page.wrapping_add(byte) & 0xff) as u8);
        }
    }
    write_u32(edu + EDU_DMA_SRC, info.bus_addr as u32);
    write_u32(edu + EDU_DMA_DST, EDU_BUFFER);
    write_u32(edu + EDU_DMA_CNT, EDU_DMA_COUNT);
    write_u32(edu + EDU_DMA_CMD, EDU_CMD_RUN);
    if !dma_poll(edu) {
        return Err("edu ram->device timed out");
    }
    println!(
        "s921: buffer bus={:#x} pages={} protected=yes",
        info.bus_addr, DMA_PAGES
    );
    handle_close(buffer).map_err(|_| "close buffer")?;
    println!("s921: dma closed");
    Ok(())
}

/// Two uname calls must return the same immutable boot record.
fn uname_cache() -> Result<(), &'static str> {
    let mut first = Uname::zeroed();
    let mut second = Uname::zeroed();
    uname(&mut first).map_err(|_| "uname first")?;
    uname(&mut second).map_err(|_| "uname second")?;
    if first != second {
        return Err("uname calls differ");
    }
    let sysname = Uname::field_str(&first.sysname).ok_or("sysname missing")?;
    let release = Uname::field_str(&first.release).ok_or("release missing")?;
    let machine = Uname::field_str(&first.machine).ok_or("machine missing")?;
    if sysname != "RavenBSD" || release != "0.1" || machine.is_empty() {
        return Err("uname fields differ");
    }
    println!(
        "s921: uname cached ok sysname={} release={} version={}",
        sysname,
        release,
        Uname::field_str(&first.version).unwrap_or("")
    );
    Ok(())
}

/// A four-KiB request must return four KiB of qualified, non-identical bytes.
fn bulk_getrandom() -> Result<(), &'static str> {
    let mut first = [0u8; RANDOM_LEN];
    let mut second = [0u8; RANDOM_LEN];
    let n = getrandom(&mut first, GRND_NONBLOCK).map_err(|_| "getrandom first")?;
    if n != RANDOM_LEN {
        return Err("getrandom short read");
    }
    let n = getrandom(&mut second, GRND_NONBLOCK).map_err(|_| "getrandom second")?;
    if n != RANDOM_LEN {
        return Err("getrandom second short read");
    }
    if first == second {
        return Err("getrandom returned identical buffers");
    }
    if first.iter().all(|&byte| byte == 0) {
        return Err("getrandom returned all zeroes");
    }
    println!("s921: getrandom ok bytes={}", RANDOM_LEN);
    Ok(())
}

/// A bounded ring read must return complete records with the ABI header.
fn klog_staging() -> Result<(), &'static str> {
    let mut buffer = [0u8; KLOG_LEN];
    let mut info = KlogInfo::default();
    let n = klog_read(0, &mut buffer, &mut info).map_err(|_| "klog read")?;
    if info.version != raven_abi::types::klog::VERSION {
        return Err("klog version differs");
    }
    if n == 0 || info.next_cursor == 0 {
        return Err("klog returned no records");
    }
    if info.next_cursor < info.first_cursor {
        return Err("klog cursor moved backwards");
    }
    if n > KLOG_LEN {
        return Err("klog overran the buffer");
    }
    // Every returned record starts with the fixed header; walk them and make
    // sure each declared body length stays inside the returned bytes.
    let mut position = 0usize;
    while position < n {
        let record = buffer.get(position..n).ok_or("klog record out of range")?;
        let header = record
            .get(..raven_abi::types::klog::HEADER_LEN)
            .ok_or("klog short header")?;
        let body = u16::from_le_bytes([
            *header.get(10).ok_or("klog header")?,
            *header.get(11).ok_or("klog header")?,
        ]) as usize;
        if body > raven_abi::types::klog::MAX_BODY {
            return Err("klog body too large");
        }
        let size = raven_abi::types::klog::HEADER_LEN
            .checked_add(body)
            .ok_or("klog record overflow")?;
        if record.len() < size {
            return Err("klog record truncated");
        }
        position = position.saturating_add(size);
    }
    println!("s921: klog ok bytes={}", n);
    Ok(())
}

/// Find the `edu` BAR through the ACPI MCFG/ECAM window and open it so the next
/// `DMA_ALLOC` binds to that PCI function.
fn find_edu(root: Handle) -> Result<usize, &'static str> {
    let acpi = boot_blob(root, BLOB_ACPI).map_err(|_| "acpi blob")?;
    let blob = map_memory(Handle::SELF_PROC, acpi, PAGE, prot::READ).map_err(|_| "acpi map")?;
    if read_u32(blob) != BLOB_MAGIC {
        return Err("acpi magic");
    }
    let table_count = read_u32(blob + 16) as usize;
    let directory = read_u32(blob + 20) as usize;
    let mut mcfg_offset = 0usize;
    let mut index = 0usize;
    while index < table_count {
        let entry = directory
            .checked_add(index.saturating_mul(BLOB_ENTRY))
            .ok_or("blob entry overflow")?;
        if read_u32(blob + entry) == u32::from_le_bytes(*b"MCFG") {
            mcfg_offset = read_u32(blob + entry + 8) as usize;
            break;
        }
        index = index.saturating_add(1);
    }
    if mcfg_offset == 0 {
        return Err("no MCFG");
    }
    let ecam_base = read_u64(blob + mcfg_offset + 44);
    if ecam_base == 0 {
        return Err("no ECAM base");
    }

    let ecam_region =
        mmio_create(root, ecam_base, ECAM_BUS_BYTES as usize).map_err(|_| "ecam mmio")?;
    let ecam = map_memory(
        Handle::SELF_PROC,
        ecam_region,
        ECAM_BUS_BYTES as usize,
        prot::READ,
    )
    .map_err(|_| "ecam map")?;
    let mut device = 0usize;
    while device < 32 {
        let config = ecam + device.saturating_mul(ECAM_DEVICE_STRIDE);
        let vendor = read_u16(config);
        if vendor == 0xFFFF {
            device = device.saturating_add(1);
            continue;
        }
        if vendor == EDU_VENDOR && read_u16(config + 2) == EDU_DEVICE {
            let bar0 = read_u32(config + 0x10);
            if bar0 & 1 != 0 || bar0 == 0 {
                return Err("edu bar0 missing");
            }
            println!("s921: edu bdf=00:{:02x}.0", device);
            let region = mmio_create(root, u64::from(bar0), PAGE).map_err(|_| "edu mmio")?;
            let edu = map_memory(Handle::SELF_PROC, region, PAGE, prot::READ | prot::WRITE)
                .map_err(|_| "edu map")?;
            if read_u32(edu) != 0x0100_00ed {
                return Err("edu id");
            }
            return Ok(edu);
        }
        device = device.saturating_add(1);
    }
    Err("edu not found")
}

fn dma_poll(edu: usize) -> bool {
    let mut spins = 0u32;
    while read_u32_volatile(edu + EDU_DMA_CMD) & EDU_CMD_RUN != 0 {
        spins = spins.saturating_add(1);
        if spins > 10_000_000 {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

fn read_u16(address: usize) -> u16 {
    // SAFETY: the fixture reads its own mappings.
    unsafe { (address as *const u16).read_unaligned() }
}

fn read_u32(address: usize) -> u32 {
    // SAFETY: the fixture reads its own mappings.
    unsafe { (address as *const u32).read_unaligned() }
}

fn read_u32_volatile(address: usize) -> u32 {
    // SAFETY: the fixture reads a naturally aligned device register in its own mapping.
    unsafe { (address as *const u32).read_volatile() }
}

fn read_u64(address: usize) -> u64 {
    // SAFETY: the fixture reads its own mappings.
    unsafe { (address as *const u64).read_unaligned() }
}

fn write_u8(address: usize, value: u8) {
    // SAFETY: the fixture writes its own mappings.
    unsafe {
        (address as *mut u8).write_unaligned(value);
    }
}

fn write_u32(address: usize, value: u32) {
    // SAFETY: the fixture writes its own device or DMA mapping.
    unsafe {
        (address as *mut u32).write_volatile(value);
    }
}
