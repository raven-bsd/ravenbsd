// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Rust declarations matching the module lifecycle C ABI in `include/raven_module.h`.

/// Version understood by the kernel loader.
pub const ABI_V1: u32 = 1;

/// Read-only API table passed to the module's entry point.
#[repr(C)]
pub struct ModuleApiV1 {
    /// Version of this table.
    pub version: u32,
    /// Size in bytes, including any fields appended in this version.
    pub size: u32,
}

/// Return zero on success, or undo any partial setup and return an error.
pub type ModuleInit = unsafe extern "C" fn(api: *const ModuleApiV1) -> i32;

/// Return zero on success, or leave the active module intact and return an error.
pub type ModuleFini = unsafe extern "C" fn() -> i32;
