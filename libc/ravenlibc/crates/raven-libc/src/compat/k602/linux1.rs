// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Linux-personality ABI entries the package pool links: TLS address resolution, the glibc
//! allocation alias and the two range/pipe hints.
//!
//! `sync_file_range` has no range primitive in the Raven VFS; it flushes the whole file through
//! the same `fsync` path, which is a superset of the requested range. `vmsplice` has no
//! zero-copy page primitive; it gathers through `writev`, so the data outcome is the same and
//! only the page-transfer optimisation is absent. Both are recorded as kernel capability
//! absences in the K600-122 report, not hidden stubs.

use core::ffi::{c_int, c_void};
use core::sync::atomic::Ordering;

use raven_libc_abi::structs::Iovec;
use raven_libc_thread::raw::SysKernel;

use super::misc5::LOADER_TLS_RESOLVER;
use super::*;

/// `__tls_get_addr`: the dynamic TLS resolver as a libc export.
///
/// The loader exports the strong resolver with the per-thread lazy DTV allocator, but the
/// runtime lookup finds this libc copy first in the main DAG. The loader installs its address
/// here before the program entry, so a shared object's general-dynamic TLS is grown on the
/// thread instead of being resolved against libc's executable-only DTV. The libc fallback
/// keeps a static binary (and a call before the loader's hook) working.
///
/// # Safety
/// `index` is NULL or points to the two-word `{ module, offset }` TLS descriptor.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __tls_get_addr(index: *mut usize) -> *mut u8 {
    if index.is_null() {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EFAULT as u16,
        ));
        return core::ptr::null_mut();
    }
    let resolver = LOADER_TLS_RESOLVER.load(Ordering::Acquire);
    if resolver != 0 {
        // SAFETY: the loader installed a function with this exact C ABI before the entry.
        let resolve: unsafe extern "C" fn(*mut usize) -> *mut u8 =
            unsafe { core::mem::transmute(resolver) };
        // SAFETY: the descriptor contract is the same as this function's.
        return unsafe { resolve(index) };
    }
    // SAFETY: the caller passes the ABI descriptor; both words are readable.
    let module = unsafe { *index };
    // SAFETY: the offset is the second descriptor word.
    let offset = unsafe { *index.add(1) };
    raven_libc_thread::tls_access::tls_get_addr(&SysKernel, module, offset) as *mut u8
}

/// `__libc_free`: the glibc allocation alias.
///
/// # Safety
/// `pointer` is NULL or a live allocation from this allocator.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __libc_free(pointer: *mut c_void) {
    // SAFETY: the caller contract is `free`'s.
    unsafe { crate::malloc::free::free(pointer) };
}

/// `sync_file_range`: flush the file before returning.
///
/// # Safety
/// `fd` is a descriptor owned by the caller; no pointer is dereferenced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sync_file_range(
    fd: c_int,
    _offset: i64,
    _nbytes: i64,
    _flags: u32,
) -> c_int {
    // SAFETY: `fsync` only validates and flushes the descriptor.
    unsafe { crate::unistd::fsync::fsync(fd) }
}

/// `vmsplice`: move the iovec data into the pipe.
///
/// # Safety
/// `iov` follows the `writev` contract: NULL with a zero count, or `count` initialised entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vmsplice(
    fd: c_int,
    iov: *const Iovec,
    count: usize,
    _flags: u32,
) -> isize {
    let count = c_int::try_from(count).unwrap_or(c_int::MAX);
    // SAFETY: the caller's iovec contract is passed through.
    unsafe { crate::unistd::writev::writev(fd, iov, count) }
}
