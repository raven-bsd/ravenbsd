// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host model harness for S985.
//!
//! The shell's `time` module is `#[cfg(target_os = "none")]`, so its own `_ut.rs` tests do not
//! run under `cargo nextest -p raven-libc`. This crate includes the production `timer_registry`
//! and `timer_create` sources unchanged and supplies only the shell seams they call (`errno`,
//! `getpid`, `ShellTime`). The production files remain the code under test.
#![allow(dead_code)] // the shell seams are only reached by the production paths, not the model

extern crate alloc;

pub mod ffi {
    //! Minimal `errno` seam matching the shell's `crate::ffi::errno`.
    pub mod errno {
        use core::sync::atomic::{AtomicI32, Ordering};

        use raven_libc_abi::errno::Errno;

        static CELL: AtomicI32 = AtomicI32::new(0);

        pub fn set(error: Errno) {
            CELL.store(i32::from(error.0), Ordering::SeqCst);
        }

        pub fn get() -> i32 {
            CELL.load(Ordering::SeqCst)
        }
    }
}

pub mod process {
    //! Minimal `getpid` seam matching the shell's `crate::process::getpid`.
    pub mod getpid {
        pub fn getpid() -> i32 {
            1
        }
    }
}

pub mod time;
