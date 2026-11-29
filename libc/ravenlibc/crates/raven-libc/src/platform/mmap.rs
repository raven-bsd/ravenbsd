// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mmap(2)` and `mremap(2)`.
#[cfg(target_os = "none")]
use core::ffi::{c_int, c_void};

use raven_libc_abi::mman;
use raven_libc_platform::Errno;

/// Page size from `raven-abi` (4096 on all supported architectures).
const PAGE_SIZE: usize = raven_abi::PAGE_SIZE;

/// The mapping operations a remap needs, kept behind a seam so the host tests can
/// exercise the exact decision and copy path without the target-only platform.
pub(crate) trait RemapOps {
    /// Map `len` bytes, exactly at `hint` when `fixed`, and return the address.
    fn map(&mut self, hint: usize, len: usize, fixed: bool) -> Result<usize, Errno>;
    /// Unmap `len` bytes at `addr`.
    fn unmap(&mut self, addr: usize, len: usize) -> Result<(), Errno>;
}

/// Round a length up to a whole page.
fn page_round(len: usize) -> Result<usize, Errno> {
    len.checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
        .ok_or(Errno::ENOMEM)
}

/// The remap decision and move path.
///
/// This follows the NetBSD `uvm_mremap` easy cases: an unchanged or shrunken range
/// stays in place, a grow without `MREMAP_MAYMOVE` is attempted in place, and a move
/// maps the new range, copies the overlapping prefix and unmaps the old range. The
/// platform has no page-table remap operation, so a move copies through the new
/// mapping instead of moving the VMA.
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
    if fixed {
        let old_end = old_address.checked_add(old_len).ok_or(Errno::ENOMEM)?;
        let new_end = new_address.checked_add(new_len).ok_or(Errno::ENOMEM)?;
        if new_address < old_end && old_address < new_end {
            return Err(Errno::EINVAL);
        }
    }

    // The easy cases: an unchanged or shrunken mapping stays where it is.
    if !fixed && new_size <= old_size {
        if new_len < old_len {
            let tail = old_address.checked_add(new_len).ok_or(Errno::ENOMEM)?;
            let removed = old_len.checked_sub(new_len).ok_or(Errno::EINVAL)?;
            ops.unmap(tail, removed)?;
        }
        return Ok(old_address);
    }

    // Without MAYMOVE only an in-place extension can succeed. Map the extra pages
    // at the exact hint; a different address means the range was busy and the new
    // mapping is dropped again.
    if !maymove {
        let hint = old_address.checked_add(old_len).ok_or(Errno::ENOMEM)?;
        let added = new_len.checked_sub(old_len).ok_or(Errno::EINVAL)?;
        let got = ops.map(hint, added, false).map_err(|_| Errno::ENOMEM)?;
        if got == hint {
            return Ok(old_address);
        }
        let _ = ops.unmap(got, added);
        return Err(Errno::ENOMEM);
    }

    let target = if fixed { new_address } else { 0 };
    let got = ops.map(target, new_len, fixed)?;
    let copy_len = core::cmp::min(old_len, new_len);
    // SAFETY: both ranges are live user mappings of at least the copied length; a
    // fixed destination is rejected when it overlaps the source, and a caller-chosen
    // destination is by definition free.
    unsafe {
        core::ptr::copy_nonoverlapping(old_address as *const u8, got as *mut u8, copy_len);
    }
    if let Err(error) = ops.unmap(old_address, old_len) {
        let _ = ops.unmap(got, new_len);
        return Err(error);
    }
    Ok(got)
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

/// The target platform operations: private anonymous read/write mappings.
#[cfg(target_os = "none")]
struct PlatformRemap;

#[cfg(target_os = "none")]
impl RemapOps for PlatformRemap {
    fn map(&mut self, hint: usize, len: usize, fixed: bool) -> Result<usize, Errno> {
        let mut flags = mman::MAP_PRIVATE | mman::MAP_ANONYMOUS;
        if fixed {
            flags |= mman::MAP_FIXED;
        }
        raven_libc_platform::mem::mmap(
            crate::ffi::platform::global(),
            hint,
            len,
            (raven_abi::types::prot::READ | raven_abi::types::prot::WRITE) as i32,
            flags,
            -1,
            0,
        )
    }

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
