// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! DMA2 `/init` fixture: report the live DMA isolation class and prove the fail-closed policy.
//!
//! The fixture allocates a default buffer and prints exactly one `DmaInfo` isolation class,
//! then requires `DMA_FLAG_REQUIRE_ISOLATED`. On a protected VT-d domain the required allocation
//! is granted with a non-zero domain id; on an unprotected or window domain it must fail with
//! `EOPNOTSUPP`. The check before the PCI device hint proves that a VT-d machine does not treat a
//! missing hint as isolated. On x86-64 the fixture opens the `edu` BAR (the kernel device hint)
//! between the two required allocations.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::syscall::{
    DMA_FLAG_REQUIRE_ISOLATED, DMA_INFO_ISOLATED, DMA_INFO_ISOLATION_MASK, DMA_INFO_UNPROTECTED,
    DMA_INFO_WINDOW,
};
use raven_abi::types::Handle;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{DmaInfo, boot_blob, dma_alloc, dma_info, map_mmio};
#[cfg(target_arch = "x86_64")]
use raven_rt::sys::{map_mmio_mut, mmio_create};

entry!(main);

const PAGE: usize = 4096;
const DMA_LEN: usize = 2 * PAGE;
const DMA_MASK_BITS: u32 = 64;
const BLOB_DTB: u32 = 2;
#[cfg(target_arch = "x86_64")]
const BLOB_ACPI: u32 = 1;
#[cfg(target_arch = "x86_64")]
const BLOB_MAGIC: u32 = 0x3143_4152;
#[cfg(target_arch = "x86_64")]
const BLOB_ENTRY: usize = 20;
#[cfg(target_arch = "x86_64")]
const ECAM_BUS_BYTES: usize = 1 << 20;
#[cfg(target_arch = "x86_64")]
const ECAM_DEVICE_STRIDE: usize = 0x8000;
#[cfg(target_arch = "x86_64")]
const EDU_VENDOR: u16 = 0x1234;
#[cfg(target_arch = "x86_64")]
const EDU_DEVICE: u16 = 0x11e8;
#[cfg(target_arch = "x86_64")]
const EDU_ID: u32 = 0x0100_00ed;

#[cfg(target_arch = "x86_64")]
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    Some(u16::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

#[cfg(target_arch = "x86_64")]
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

#[cfg(target_arch = "x86_64")]
fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    Some(u64::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_be_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

/// The single isolation class in a `DmaInfo.flags` value, or `None` for an invalid class.
fn class(flags: u32) -> Option<&'static str> {
    match flags & DMA_INFO_ISOLATION_MASK {
        DMA_INFO_UNPROTECTED => Some("unprotected"),
        DMA_INFO_WINDOW => Some("window"),
        DMA_INFO_ISOLATED => Some("isolated"),
        _ => None,
    }
}

/// Print the firmware DTB size, when the boot path supplied one.
fn dtb_probe() {
    let handle = match boot_blob(Handle::ROOT_DEVICE, BLOB_DTB) {
        Ok(handle) => handle,
        Err(_) => {
            println!("dma-isolation: dtb none");
            return;
        }
    };
    let bytes = match map_mmio(handle, PAGE) {
        Ok(bytes) => bytes,
        Err(error) => {
            println!("dma-isolation: dtb map failed {error:?}");
            return;
        }
    };
    match (read_be_u32(bytes, 0), read_be_u32(bytes, 4)) {
        (Some(magic), Some(len)) => {
            println!("dma-isolation: dtb len={len} magic=0x{magic:x}");
        }
        _ => println!("dma-isolation: dtb short"),
    }
}

/// Allocate without a flag and print the reported class and domain id.
fn default_allocation() -> Option<&'static str> {
    let handle = match dma_alloc(Handle::ROOT_DEVICE, DMA_LEN, PAGE, DMA_MASK_BITS, 0) {
        Ok(handle) => handle,
        Err(error) => {
            println!("dma-isolation: default alloc failed {error:?}");
            return None;
        }
    };
    let info: DmaInfo = match dma_info(handle) {
        Ok(info) => info,
        Err(error) => {
            println!("dma-isolation: default info failed {error:?}");
            return None;
        }
    };
    let Some(name) = class(info.flags) else {
        println!("dma-isolation: default invalid flags=0x{:x}", info.flags);
        return None;
    };
    println!("dma-isolation: default class={name} domain={}", info.pad);
    Some(name)
}

/// Require isolation; return whether the kernel granted a real IOMMU domain.
fn require_check(label: &str) -> Option<bool> {
    let handle = match dma_alloc(
        Handle::ROOT_DEVICE,
        PAGE,
        PAGE,
        DMA_MASK_BITS,
        DMA_FLAG_REQUIRE_ISOLATED,
    ) {
        Ok(handle) => handle,
        Err(Errno::EOPNOTSUPP) => {
            println!("dma-isolation: require-{label} refused EOPNOTSUPP");
            return Some(false);
        }
        Err(error) => {
            println!("dma-isolation: require-{label} unexpected {error:?}");
            return None;
        }
    };
    let info = match dma_info(handle) {
        Ok(info) => info,
        Err(error) => {
            println!("dma-isolation: require-{label} info failed {error:?}");
            return Some(false);
        }
    };
    match class(info.flags) {
        Some("isolated") if info.pad != 0 => {
            println!(
                "dma-isolation: require-{label} granted class=isolated domain={}",
                info.pad
            );
            Some(true)
        }
        Some(name) => {
            println!(
                "dma-isolation: require-{label} granted class={name} domain={}",
                info.pad
            );
            Some(false)
        }
        None => {
            println!(
                "dma-isolation: require-{label} invalid flags=0x{:x}",
                info.flags
            );
            Some(false)
        }
    }
}

/// Open the `edu` BAR so the kernel records the VT-d device hint for the next allocation.
#[cfg(target_arch = "x86_64")]
fn open_device_hint() -> bool {
    let root = Handle::ROOT_DEVICE;
    let acpi = match boot_blob(root, BLOB_ACPI) {
        Ok(handle) => handle,
        Err(error) => {
            println!("dma-isolation: acpi blob {error:?}");
            return false;
        }
    };
    let blob = match map_mmio(acpi, PAGE) {
        Ok(blob) => blob,
        Err(error) => {
            println!("dma-isolation: acpi map {error:?}");
            return false;
        }
    };
    if read_u32(blob, 0) != Some(BLOB_MAGIC) {
        println!("dma-isolation: acpi magic");
        return false;
    }
    let (Some(count), Some(directory)) = (read_u32(blob, 16), read_u32(blob, 20)) else {
        println!("dma-isolation: acpi header");
        return false;
    };
    let mut mcfg = 0usize;
    for index in 0..count as usize {
        let Some(entry) = (directory as usize).checked_add(index.saturating_mul(BLOB_ENTRY)) else {
            break;
        };
        if read_u32(blob, entry) == Some(u32::from_le_bytes(*b"MCFG")) {
            if let Some(offset) = read_u32(blob, entry.saturating_add(8)) {
                mcfg = offset as usize;
            }
            break;
        }
    }
    let Some(ecam_base) = read_u64(blob, mcfg.saturating_add(44)) else {
        println!("dma-isolation: no MCFG");
        return false;
    };
    if ecam_base == 0 {
        println!("dma-isolation: no ECAM base");
        return false;
    }
    let ecam_region = match mmio_create(root, ecam_base, ECAM_BUS_BYTES, 0) {
        Ok(handle) => handle,
        Err(error) => {
            println!("dma-isolation: ecam mmio {error:?}");
            return false;
        }
    };
    let ecam = match map_mmio(ecam_region, ECAM_BUS_BYTES) {
        Ok(ecam) => ecam,
        Err(error) => {
            println!("dma-isolation: ecam map {error:?}");
            return false;
        }
    };
    for device in 0..32usize {
        let config = device.saturating_mul(ECAM_DEVICE_STRIDE);
        if read_u16(ecam, config) == Some(0xffff) {
            continue;
        }
        if read_u16(ecam, config) != Some(EDU_VENDOR)
            || read_u16(ecam, config.saturating_add(2)) != Some(EDU_DEVICE)
        {
            continue;
        }
        let Some(bar0) = read_u32(ecam, config.saturating_add(0x10)) else {
            println!("dma-isolation: edu bar missing");
            return false;
        };
        if bar0 & 1 != 0 || bar0 == 0 {
            println!("dma-isolation: edu bar0 invalid");
            return false;
        }
        let region = match mmio_create(root, u64::from(bar0), PAGE, 0) {
            Ok(handle) => handle,
            Err(error) => {
                println!("dma-isolation: edu mmio {error:?}");
                return false;
            }
        };
        let bar = match map_mmio_mut(region, PAGE) {
            Ok(bar) => bar,
            Err(error) => {
                println!("dma-isolation: edu map {error:?}");
                return false;
            }
        };
        if read_u32(bar, 0) != Some(EDU_ID) {
            println!("dma-isolation: edu id differs");
            return false;
        }
        println!("dma-isolation: edu bdf=00:{device:02x}.0");
        return true;
    }
    println!("dma-isolation: edu not found");
    false
}

#[cfg(not(target_arch = "x86_64"))]
fn open_device_hint() -> bool {
    false
}

fn main(_args: raven_rt::Args) -> i32 {
    println!("dma-isolation: start");
    dtb_probe();
    let before = require_check("before-hint");
    let _hint = open_device_hint();
    let default = default_allocation();
    let after = require_check("after-hint");
    let Some(before) = before else {
        return 1;
    };
    let Some(default) = default else {
        return 1;
    };
    let Some(after) = after else {
        return 1;
    };
    // Fail closed: only an isolated default domain grants a required-isolation allocation; the
    // allocation before the device hint must never have been granted.
    if !before && after == (default == "isolated") {
        println!("dma-isolation: done");
        0
    } else {
        println!("dma-isolation: inconsistent before={before} default={default} after={after}");
        1
    }
}
