// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! DMA1 `/init` fixture: aarch64 cached DMA coherency.
//!
//! The fixture allocates a cached DMA buffer and requires `DMA_INFO_SYNC_REQUIRED`; allocates
//! an explicit Normal-NC buffer and requires the bit to be clear; maps and round-trips both; and
//! requires `DMA_FLAG_REQUIRE_ISOLATED` to fail with `EOPNOTSUPP` on the unprotected QEMU
//! `virt` domain. The cache maintenance itself is proven on the native Pi 4 (R05); QEMU TCG
//! does not model the data cache.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::syscall::{
    DMA_FLAG_NON_CACHEABLE, DMA_FLAG_REQUIRE_ISOLATED, DMA_INFO_SYNC_REQUIRED, Syscall,
};
use raven_abi::types::{Handle, map, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{DmaInfo, dma_alloc, dma_info, exit, syscall6};

entry!(main);

const PAGE: usize = 4096;
const ROOT: Handle = Handle::ROOT_DEVICE;
const DMA_LEN: usize = 2 * PAGE;
const DMA_MASK_BITS: u32 = 32;

fn result(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

fn map_region(object: Handle, len: usize) -> Result<usize, Errno> {
    // SAFETY: scalar arguments follow the RavenBSD syscall ABI; the mapping is private and
    // read/write, and the kernel chooses a free virtual range.
    result(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            object.0 as usize,
            0,
            0,
            len,
            map::pack(prot::READ | prot::WRITE, 0),
        )
    })
}

fn write_u64(address: usize, value: u64) {
    // SAFETY: `address` is inside a mapping created by `MAP` for the fixture's address space.
    unsafe { (address as *mut u64).write_volatile(value) }
}

fn read_u64(address: usize) -> u64 {
    // SAFETY: `address` is inside a mapping created by `MAP` for the fixture's address space.
    unsafe { (address as *const u64).read_volatile() }
}

fn round_trip(name: &str, handle: Handle, value: u64) -> bool {
    let address = match map_region(handle, DMA_LEN) {
        Ok(address) => address,
        Err(error) => {
            println!("dma-sync: {name} map failed {error:?}");
            return false;
        }
    };
    write_u64(address, value);
    if read_u64(address) != value {
        println!("dma-sync: {name} roundtrip mismatch");
        return false;
    }
    println!("dma-sync: {name} roundtrip ok");
    true
}

fn cached_buffer() -> bool {
    let handle = match dma_alloc(ROOT, DMA_LEN, PAGE, DMA_MASK_BITS, 0) {
        Ok(handle) => handle,
        Err(error) => {
            println!("dma-sync: cached alloc failed {error:?}");
            return false;
        }
    };
    let info: DmaInfo = match dma_info(handle) {
        Ok(info) => info,
        Err(error) => {
            println!("dma-sync: cached info failed {error:?}");
            return false;
        }
    };
    if info.flags & DMA_INFO_SYNC_REQUIRED == 0 {
        println!("dma-sync: cached flags=0x{:x} sync=no", info.flags);
        return false;
    }
    if info.flags & 7 != 1 {
        println!("dma-sync: cached isolation flags=0x{:x}", info.flags);
        return false;
    }
    println!(
        "dma-sync: cached bus=0x{:x} len={} flags=0x{:x} sync=yes",
        info.bus_addr, info.len, info.flags
    );
    round_trip("cached", handle, 0x0123_4567_89ab_cdef)
}

fn uncached_buffer() -> bool {
    let handle = match dma_alloc(
        ROOT,
        DMA_LEN,
        PAGE,
        DMA_MASK_BITS,
        DMA_FLAG_NON_CACHEABLE,
    ) {
        Ok(handle) => handle,
        Err(error) => {
            println!("dma-sync: uncached alloc failed {error:?}");
            return false;
        }
    };
    let info: DmaInfo = match dma_info(handle) {
        Ok(info) => info,
        Err(error) => {
            println!("dma-sync: uncached info failed {error:?}");
            return false;
        }
    };
    if info.flags & DMA_INFO_SYNC_REQUIRED != 0 {
        println!("dma-sync: uncached flags=0x{:x} sync=yes", info.flags);
        return false;
    }
    println!(
        "dma-sync: uncached bus=0x{:x} len={} flags=0x{:x} sync=no",
        info.bus_addr, info.len, info.flags
    );
    round_trip("uncached", handle, 0xfedc_ba98_7654_3210)
}

fn isolation_flag() -> bool {
    match dma_alloc(
        ROOT,
        PAGE,
        PAGE,
        DMA_MASK_BITS,
        DMA_FLAG_REQUIRE_ISOLATED,
    ) {
        Err(Errno::EOPNOTSUPP) => {
            println!("dma-sync: isolated refused");
            true
        }
        Err(error) => {
            println!("dma-sync: isolated unexpected {error:?}");
            false
        }
        Ok(_) => {
            println!("dma-sync: isolated unexpectedly granted");
            false
        }
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    println!("dma-sync: start");
    if !cached_buffer() || !uncached_buffer() || !isolation_flag() {
        return 1;
    }
    println!("dma-sync: done");
    0
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    println!("dma-sync: panic");
    exit(2)
}
