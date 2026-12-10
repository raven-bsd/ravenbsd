// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S792 `/init` fixture: the sub-page virtio-mmio transport must map.
//!
//! QEMU's `virt` machine places a `virtio-net-device` on `virtio-mmio-bus.31` at
//! `0x0a003e00`. The transport registers are 0xe00 bytes into the containing page, so this
//! fixture creates the region from the device-tree base, maps the page range the kernel reports,
//! and reads the virtio identity at the in-page offset. It also pins the aligned path, the
//! mapped length for an offset window and the invalid/overflow refusals.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_driver::MmioRegion;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{exit, handle_close, map_mmio_mut, mmio_create};

entry!(main);

const PAGE: usize = 4096;
const HEADER_PAGE: u64 = 0x0a00_0000;
const NIC_TRANSPORT: u64 = 0x0a00_3e00;
const NIC_OFFSET: usize = 0x0e00;
const RAM_PAGE: u64 = 0x4000_0000;
const MAGIC: u32 = 0x7472_6976;
const VERSION: u32 = 2;
const DEVICE_ID_NET: u32 = 1;

fn read_identity(window: &'static mut [u8], offset: usize) -> (u32, u32, u32) {
    let region = MmioRegion::new(window);
    let magic = region.read_u32(offset).unwrap_or(0);
    let version = region.read_u32(offset + 4).unwrap_or(0);
    let device = region.read_u32(offset + 8).unwrap_or(0);
    (magic, version, device)
}

fn map(handle: Handle, len: usize) -> Option<&'static mut [u8]> {
    map_mmio_mut(handle, len).ok()
}

fn expect_error(result: Result<Handle, Errno>, expected: Errno) -> bool {
    matches!(result, Err(error) if error == expected)
}

fn main(_args: raven_rt::Args) -> i32 {
    let mut failures = 0;

    // The aligned transport path is unchanged: an empty slot still reports the identity.
    let aligned = match mmio_create(Handle::ROOT_DEVICE, HEADER_PAGE, PAGE, 0) {
        Ok(handle) => handle,
        Err(error) => {
            println!("mmio-offset: aligned create {}", error.description());
            exit(1);
        }
    };
    let aligned_window = map(aligned, PAGE).unwrap_or_else(|| {
        println!("mmio-offset: aligned map failed");
        exit(1);
    });
    let (magic, version, device) = read_identity(aligned_window, 0);
    if magic == MAGIC && version == VERSION && device == 0 {
        println!("mmio-offset: aligned magic=0x{magic:08x} version={version} device={device}");
    } else {
        println!(
            "mmio-offset: aligned bad identity magic=0x{magic:08x} version={version} device={device}"
        );
        failures += 1;
    }
    let _ = handle_close(aligned);

    // The discovered transport at 0x0a003e00 is a sub-page window. The capability must cover
    // the containing 0x2000-byte page range and the NIC identity must be at the in-page offset.
    let transport = match mmio_create(Handle::ROOT_DEVICE, NIC_TRANSPORT, PAGE, 0) {
        Ok(handle) => handle,
        Err(error) => {
            println!("mmio-offset: subpage create {}", error.description());
            exit(1);
        }
    };
    let transport_window = map(transport, 2 * PAGE).unwrap_or_else(|| {
        println!("mmio-offset: subpage map failed");
        exit(1);
    });
    let (magic, version, device) = read_identity(transport_window, NIC_OFFSET);
    if magic == MAGIC && version == VERSION && device == DEVICE_ID_NET {
        println!(
            "mmio-offset: subpage base=0x{NIC_TRANSPORT:x} offset=0x{NIC_OFFSET:x} magic=0x{magic:08x} version={version} device={device}"
        );
    } else {
        println!(
            "mmio-offset: subpage bad identity magic=0x{magic:08x} version={version} device={device}"
        );
        failures += 1;
    }
    // The register window at the offset is reachable through a page-granular mapping of the
    // requested length as well: the first page contains offset..0x1000.
    let short_window = map(transport, PAGE).unwrap_or_else(|| {
        println!("mmio-offset: subpage short map failed");
        exit(1);
    });
    let (magic, _, device) = read_identity(short_window, NIC_OFFSET);
    if magic == MAGIC && device == DEVICE_ID_NET {
        println!("mmio-offset: window len=0x2000 short-map=ok");
    } else {
        println!("mmio-offset: window bad identity magic=0x{magic:08x} device={device}");
        failures += 1;
    }
    let _ = handle_close(transport);

    // Invalid and overflow cases still fail.
    let zero = expect_error(
        mmio_create(Handle::ROOT_DEVICE, NIC_TRANSPORT, 0, 0),
        Errno::EINVAL,
    );
    let attrs = expect_error(
        mmio_create(Handle::ROOT_DEVICE, NIC_TRANSPORT, PAGE, 1),
        Errno::EINVAL,
    );
    let overflow = expect_error(
        mmio_create(Handle::ROOT_DEVICE, 0xffff_ffff_ffff_f000, 2 * PAGE, 0),
        Errno::EINVAL,
    );
    let ram = expect_error(
        mmio_create(Handle::ROOT_DEVICE, RAM_PAGE, PAGE, 0),
        Errno::EPERM,
    );
    let ram_offset = expect_error(
        mmio_create(Handle::ROOT_DEVICE, RAM_PAGE + NIC_OFFSET as u64, 0x200, 0),
        Errno::EPERM,
    );
    if zero && attrs && overflow && ram && ram_offset {
        println!("mmio-offset: negatives ok");
    } else {
        println!(
            "mmio-offset: negatives zero={zero} attrs={attrs} overflow={overflow} ram={ram} ram_offset={ram_offset}"
        );
        failures += 1;
    }

    if failures == 0 {
        println!("mmio-offset: ok");
        exit(0)
    } else {
        println!("mmio-offset: failures={failures}");
        exit(1)
    }
}
