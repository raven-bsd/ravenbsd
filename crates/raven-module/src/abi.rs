// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Rust declarations matching the module lifecycle C ABI in `include/raven_module.h`.

use core::ffi::c_void;

/// Version understood by the kernel loader.
pub const ABI_V1: u32 = 1;

/// Read-only API table passed to the module's entry point.
#[repr(C)]
pub struct ModuleApiV1 {
    /// Version of this table.
    pub version: u32,
    /// Size in bytes, including any fields appended in this version.
    pub size: u32,
    /// Attempt a zeroed allocation with the given size and alignment.
    pub allocate: extern "C" fn(size: usize, alignment: usize) -> *mut c_void,
    /// Return a live allocation using its exact original size and alignment.
    pub release: unsafe extern "C" fn(address: *mut c_void, size: usize, alignment: usize),
    /// Nanoseconds on Raven's monotonic clock.
    pub monotonic_ns: extern "C" fn() -> u64,
    /// Nanoseconds since the Unix epoch, using the kernel's cached clock.
    pub realtime_ns: extern "C" fn() -> u64,
}

/// Return zero on success, or undo any partial setup and return an error.
pub type ModuleInit = unsafe extern "C" fn(api: *const ModuleApiV1) -> i32;

/// Return zero on success, or leave the active module intact and return an error.
pub type ModuleFini = unsafe extern "C" fn() -> i32;
