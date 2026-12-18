// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! ARM64 real-syscall test using synthetic device DMA windows.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
mod guest {
    use raven_abi::types::Handle;
    use raven_rt::sys::{dma_alloc, dma_info, handle_close, mmio_create};
    use raven_rt::{entry, println};

    entry!(main);

    fn main(_: raven_rt::Args) -> i32 {
        // This fixture is PID 1, so perform the real console handoff before
        // exiting; otherwise its short run can finish before boot consumers drain.
        if raven_rt::sys::log_finish_boot().is_err() {
            return 6;
        }
        let root = Handle::ROOT_DEVICE;
        for (name, mmio, low, high, mask) in [
            ("pcie", 0xfd500000, 0x100000000, 0x120000000, 64),
            ("pci-bar", 0x600000000, 0x100000000, 0x120000000, 64),
            ("genet", 0xfd580000, 0x40000000, 0x60000000, 32),
            ("emmc", 0xfe340000, 0xc0000000, 0xe0000000, 32),
            ("identity", 0xfe400000, 0x40000000, 0x60000000, 32),
            ("fallback", 0xfe500000, 0xc0000000, 0xe0000000, 32),
        ] {
            let bar = match mmio_create(root, mmio, 4096, 0) {
                Ok(value) => value,
                Err(error) => {
                    println!("device-dma: {name} MMIO error={error:?}");
                    return 1;
                }
            };
            let dma = match dma_alloc(root, 1 << 20, 4096, mask, 0) {
                Ok(value) => value,
                Err(error) => {
                    println!("device-dma: {name} DMA error={error:?}");
                    return 2;
                }
            };
            let info = match dma_info(dma) {
                Ok(value) => value,
                Err(error) => {
                    println!("device-dma: info error={error:?}");
                    return 3;
                }
            };
            if info.bus_addr < low
                || info.bus_addr.saturating_add(info.len) > high
                || info.len != 1 << 20
                || !info.bus_addr.is_multiple_of(4096)
            {
                println!("device-dma: {name} wrong bus=0x{:x}", info.bus_addr);
                return 4;
            }
            if handle_close(dma).is_err() || handle_close(bar).is_err() {
                return 5;
            }
            println!("device-dma: {name} passed");
        }
        println!("device-dma: done");
        0
    }
}
