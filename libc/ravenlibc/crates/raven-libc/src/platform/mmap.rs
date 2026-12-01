// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mmap(2)` and `mremap(2)`.
#[cfg(target_os = "none")]
use core::ffi::{c_int, c_void};

use raven_libc_abi::mman;
use raven_libc_platform::Errno;

/// Page size from `raven-abi` (4096 on all supported architectures).
const PAGE_SIZE: usize = raven_abi::PAGE_SIZE;

/// The one mapping operation a shrink needs, kept behind a seam so the host tests
/// exercise the exact decision and tail release without the target-only platform.
pub(crate) trait RemapOps {
    /// Unmap `len` bytes at `addr`.
    fn unmap(&mut self, addr: usize, len: usize) -> Result<(), Errno>;
}

/// Round a length up to a whole page.
fn page_round(len: usize) -> Result<usize, Errno> {
    len.checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
        .ok_or(Errno::ENOMEM)
}

/// The remap decision.
///
/// This ports the first two easy cases of NetBSD `uvm_mremap` exactly: an unchanged
/// range stays where it is, and a shrunken range is returned unchanged after the
/// tail is unmapped. The platform has no page-table remap primitive and the
/// `mmap`/`munmap` interface does not expose the memory object behind a mapping, so
/// growth or a move cannot preserve `MAP_SHARED` or file-backed identity. Those
/// requests take the contract's "cannot move" error (`ENOMEM`) instead of silently
/// replacing the mapping with a private anonymous copy.
pub(crate) fn remap<O: RemapOps>(
    ops: &mut O,
    old_address: usize,
    old_size: usize,
    new_size: usize,
    flags: i32,
    new_address: usize,
) -> Result<usize, Errno> {
    let known = mman::MREMAP_MAYMOVE | mman::MREMAP_FIXED | mman::MREMAP_DONTUNMAP;
    if flags & !known != 0 {
        return Err(Errno::EINVAL);
    }
    // `MREMAP_DONTUNMAP` needs the kernel remap operation this platform does not have.
    if flags & mman::MREMAP_DONTUNMAP != 0 {
        return Err(Errno::EINVAL);
    }
    let fixed = flags & mman::MREMAP_FIXED != 0;
    let maymove = flags & mman::MREMAP_MAYMOVE != 0;
    if fixed && !maymove {
        return Err(Errno::EINVAL);
    }
    if old_address == 0 || !old_address.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    if old_size == 0 || new_size == 0 {
        return Err(Errno::EINVAL);
    }
    if new_size >= isize::MAX as usize {
        return Err(Errno::ENOMEM);
    }
    let old_len = page_round(old_size)?;
    let new_len = page_round(new_size)?;
    if fixed && !new_address.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }

    // NetBSD uvm_mremap easy cases. A shrink is safe for every mapping type: the
    // remaining pages keep their object, protection and sharing.
    if !fixed && new_size <= old_size {
        if new_len < old_len {
            let tail = old_address.checked_add(new_len).ok_or(Errno::ENOMEM)?;
            let removed = old_len.checked_sub(new_len).ok_or(Errno::EINVAL)?;
            ops.unmap(tail, removed)?;
        }
        return Ok(old_address);
    }

    // A grow or move needs the VMA's memory object. Returning ENOMEM is the
    // contract-permitted result and leaves the original mapping untouched.
    Err(Errno::ENOMEM)
}

/// Map `len` bytes and return the address, or `MAP_FAILED`.
///
/// # Safety
/// The caller's `mmap` contract; the platform validates the range and protection bits.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mmap(
    addr: *mut c_void,
    len: usize,
    protection: c_int,
    flags: c_int,
    fd: c_int,
    offset: i64,
) -> *mut c_void {
    let result = raven_libc_platform::mem::mmap(
        crate::ffi::platform::global(),
        addr as usize,
        len,
        protection,
        flags,
        fd,
        offset,
    );
    match result {
        Ok(address) => address as *mut c_void,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            usize::MAX as *mut c_void
        }
    }
}

/// The target platform operation: release the shrunken tail.
#[cfg(target_os = "none")]
struct PlatformRemap;

#[cfg(target_os = "none")]
impl RemapOps for PlatformRemap {
    fn unmap(&mut self, addr: usize, len: usize) -> Result<(), Errno> {
        raven_libc_platform::mem::munmap(crate::ffi::platform::global(), addr, len)
    }
}

/// `mremap(2)`.
///
/// The C declaration is `void *mremap(void *, size_t, size_t, int, ...)`. The fifth
/// argument belongs to the same integer argument register slot as a fixed parameter
/// on every supported ABI, so it is declared fixed here and read only when
/// `MREMAP_FIXED` is set.
///
/// # Safety
/// The caller's `mremap` contract: `old_address` and `new_address` name mapped
/// ranges of the stated sizes.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mremap(
    old_address: *mut c_void,
    old_size: usize,
    new_size: usize,
    flags: c_int,
    new_address: *mut c_void,
) -> *mut c_void {
    let mut ops = PlatformRemap;
    match remap(
        &mut ops,
        old_address as usize,
        old_size,
        new_size,
        flags,
        new_address as usize,
    ) {
        Ok(address) => address as *mut c_void,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            usize::MAX as *mut c_void
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "mremap_ut.rs"]
mod tests;
