// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance runner for the verified initfs subrange mapping authority.
//!
//! The crate compiles `kernel/src/initfs.rs` directly against minimal kernel-memory stubs, so the
//! witness length and the range validation are tested on the host without the bare-metal target.

#![cfg_attr(not(test), no_std)]

mod memory {
    //! Minimal kernel-memory stubs for the host build of `kernel/src/initfs.rs`.

    pub mod frame {
        pub struct PhysAddr(pub u64);

        pub fn phys_to_virt(address: PhysAddr) -> *mut u8 {
            address.0 as *mut u8
        }
    }

    pub mod paging {
        use core::cell::UnsafeCell;

        use raven_bootinfo::BootInfo;

        struct Cell(UnsafeCell<BootInfo>);

        // SAFETY: the boot path and the tests publish the initfs range before `initfs::init`
        // runs; the value is immutable afterwards.
        unsafe impl Sync for Cell {}

        static BOOT_INFO: Cell = Cell(UnsafeCell::new(BootInfo::zeroed()));

        pub fn boot_info_ptr() -> *const BootInfo {
            BOOT_INFO.0.get()
        }

        /// Publish the boot image range before `initfs::init`; tests only.
        #[cfg(test)]
        pub fn set_initfs(base: u64, len: u64) {
            // SAFETY: the cell is written once before the initfs module reads it.
            unsafe {
                (*BOOT_INFO.0.get()).initfs = raven_bootinfo::PhysRange { base, len };
            }
        }
    }
}

#[path = "../../../../../kernel/src/initfs.rs"]
mod initfs;

pub use initfs::{init, lookup, verified_len, verified_range};

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
