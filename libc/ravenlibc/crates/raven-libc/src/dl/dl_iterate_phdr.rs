// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `dl_iterate_phdr(3)`.
use core::ffi::c_int;
use core::mem::size_of;

use super::table;
use crate::start;

/// The C ABI `struct dl_phdr_info` (Linux layout, as in `include/link.h`).
#[repr(C)]
#[allow(dead_code)]
struct DlPhdrInfo {
    /// Load bias.
    dlpi_addr: usize,
    /// NUL-terminated object name.
    dlpi_name: *const u8,
    /// Program headers.
    dlpi_phdr: *const u8,
    /// Number of program headers.
    dlpi_phnum: u16,
    /// Objects added.
    dlpi_adds: u64,
    /// Objects removed.
    dlpi_subs: u64,
    /// Static TLS module id.
    dlpi_tls_modid: usize,
    /// Static TLS block address, or null.
    dlpi_tls_data: *mut u8,
}

/// The main program has the empty name in `dl_iterate_phdr`.
static MAIN_NAME: [u8; 1] = [0];

/// Walk the loaded objects through the loader table.
///
/// A static executable has no loader table. `dl_iterate_phdr` must still report the main
/// image: libunwind finds the executable's `PT_GNU_EH_FRAME` section through this callback,
/// so without it C++ exceptions abort with `_URC_END_OF_STACK`. Report the auxiliary-vector
/// program headers as one main-program record, as glibc and musl do.
///
/// # Safety
/// `callback` follows `dl_iterate_phdr`'s contract; `data` is passed through.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dl_iterate_phdr(
    callback: Option<extern "C" fn(*mut u8, usize, *mut u8) -> c_int>,
    data: *mut u8,
) -> c_int {
    let table = table::get();
    if !table.is_null() {
        // SAFETY: the table was installed by the loader.
        return unsafe { ((*table).dl_iterate_phdr)(callback, data) };
    }
    let Some(callback) = callback else {
        return 0;
    };
    let phdr = start::phdr();
    let phent = start::phent();
    let phnum = start::phnum();
    if phdr == 0 || phent == 0 || phnum == 0 {
        return 0;
    }
    let Some(length) = phent.checked_mul(phnum) else {
        return 0;
    };
    // SAFETY: the start path recorded the live auxiliary program-header values, and the
    // kernel guarantees `phnum` entries of `phent` bytes at `phdr`.
    let headers = unsafe { core::slice::from_raw_parts(phdr as *const u8, length) };
    let mut info = DlPhdrInfo {
        dlpi_addr: usize::try_from(raven_libc_elf::phdr_info::main_image_bias(
            phdr as u64,
            headers,
            phent,
        ))
        .unwrap_or(0),
        dlpi_name: MAIN_NAME.as_ptr(),
        dlpi_phdr: phdr as *const u8,
        dlpi_phnum: u16::try_from(phnum).unwrap_or(u16::MAX),
        dlpi_adds: 1,
        dlpi_subs: 1,
        dlpi_tls_modid: 1,
        dlpi_tls_data: core::ptr::null_mut(),
    };
    callback((&raw mut info).cast::<u8>(), size_of::<DlPhdrInfo>(), data)
}
