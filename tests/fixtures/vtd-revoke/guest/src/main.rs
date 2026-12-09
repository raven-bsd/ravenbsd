// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S956 VT-d revocation fixture.
//!
//! The fixture binds a four-page DMA buffer to the `edu` device and proves it is
//! live through a RAM<->device round trip. It then unmaps the CPU window and
//! closes the handle: the kernel must confirm the IOTLB revocation and reclaim
//! the contiguous frame run before the next allocation in the same domain.

#![no_std]
#![no_main]

use core::arch::asm;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, prot};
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
const EDU_CMD_FROM: u32 = 2;

const DMA_LEN: u64 = 4 * PAGE as u64;
const DMA_MASK_BITS: u32 = 28;
const DMA_INFO_UNPROTECTED: u32 = 1;

#[repr(C)]
#[derive(Default)]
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

fn unmap_memory(process: Handle, address: usize, len: usize) -> Result<(), Errno> {
    result(unsafe {
        syscall6(
            Syscall::UNMAP as usize,
            process.0 as usize,
            address,
            len,
            0,
            0,
            0,
        )
    })
    .map(|_| ())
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

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("s956: done");
            0
        }
        Err(message) => {
            println!("s956: {message}");
            1
        }
    }
}

fn run() -> Result<(), &'static str> {
    let root = Handle::ROOT_DEVICE;
    let edu = find_edu(root)?;

    let first = allocate(root)?;
    let mut info = DmaInfo::default();
    dma_info(first, &mut info).map_err(|_| "dma info a")?;
    if info.flags & DMA_INFO_UNPROTECTED != 0 || info.pad == 0 {
        return Err("first buffer is not isolated");
    }
    if info.len != DMA_LEN {
        return Err("first buffer length differs");
    }
    println!(
        "s956: buffer a bus={:#x} domain={} protected=yes",
        info.bus_addr, info.pad
    );

    let window = map_memory(
        Handle::SELF_PROC,
        first,
        DMA_LEN as usize,
        prot::READ | prot::WRITE,
    )
    .map_err(|_| "dma map a")?;
    fill(window);
    edu_copy(edu, info.bus_addr as u32, EDU_BUFFER, false)?;
    clear(window);
    edu_copy(edu, EDU_BUFFER, info.bus_addr as u32, true)?;
    verify(window)?;
    println!("s956: roundtrip a ok");

    unmap_memory(Handle::SELF_PROC, window, DMA_LEN as usize).map_err(|_| "dma unmap a")?;
    handle_close(first).map_err(|_| "close a")?;
    println!("s956: a closed");

    let second = allocate(root)?;
    let mut info = DmaInfo::default();
    dma_info(second, &mut info).map_err(|_| "dma info b")?;
    if info.flags & DMA_INFO_UNPROTECTED != 0 || info.pad == 0 {
        return Err("second buffer is not isolated");
    }
    if info.len != DMA_LEN {
        return Err("second buffer length differs");
    }
    println!(
        "s956: buffer b bus={:#x} domain={} protected=yes",
        info.bus_addr, info.pad
    );

    let window = map_memory(
        Handle::SELF_PROC,
        second,
        DMA_LEN as usize,
        prot::READ | prot::WRITE,
    )
    .map_err(|_| "dma map b")?;
    fill(window);
    edu_copy(edu, info.bus_addr as u32, EDU_BUFFER, false)?;
    clear(window);
    edu_copy(edu, EDU_BUFFER, info.bus_addr as u32, true)?;
    verify(window)?;
    println!("s956: roundtrip b ok");

    unmap_memory(Handle::SELF_PROC, window, DMA_LEN as usize).map_err(|_| "dma unmap b")?;
    handle_close(second).map_err(|_| "close b")?;
    println!("s956: b closed");
    Ok(())
}

fn allocate(root: Handle) -> Result<Handle, &'static str> {
    dma_alloc(root, DMA_LEN, PAGE as u64, DMA_MASK_BITS).map_err(|_| "dma alloc")
}

/// Fill the four pages with a position-dependent pattern.
fn fill(window: usize) {
    for page in 0..(DMA_LEN as usize / PAGE) {
        let base = window + page * PAGE;
        for byte in 0..PAGE {
            write_u8(base + byte, (page.wrapping_add(byte) & 0xff) as u8);
        }
    }
}

fn clear(window: usize) {
    for byte in 0..EDU_DMA_COUNT as usize {
        write_u8(window + byte, 0);
    }
}

fn verify(window: usize) -> Result<(), &'static str> {
    for byte in 0..EDU_DMA_COUNT as usize {
        if read_u8(window + byte) != (byte & 0xff) as u8 {
            return Err("dma data differs");
        }
    }
    Ok(())
}

/// Run one edu DMA transfer between RAM and the device buffer.
fn edu_copy(edu: usize, src: u32, dst: u32, from_device: bool) -> Result<(), &'static str> {
    write_u32(edu + EDU_DMA_SRC, src);
    write_u32(edu + EDU_DMA_DST, dst);
    write_u32(edu + EDU_DMA_CNT, EDU_DMA_COUNT);
    let command = if from_device {
        EDU_CMD_RUN | EDU_CMD_FROM
    } else {
        EDU_CMD_RUN
    };
    write_u32(edu + EDU_DMA_CMD, command);
    if dma_poll(edu) {
        Ok(())
    } else {
        Err("edu dma timed out")
    }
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
            println!("s956: edu bdf=00:{:02x}.0", device);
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

fn read_u8(address: usize) -> u8 {
    // SAFETY: the fixture reads its own mappings.
    unsafe { (address as *const u8).read_unaligned() }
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
