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

use raven_libc_abi::structs::Iovec;
use raven_libc_thread::raw::SysKernel;

use super::*;

/// `__tls_get_addr`: the dynamic TLS resolver body.
///
/// The loader exports the strong resolver and its per-thread lazy allocator; the libc
/// definition exists only so a shared object links with `-Wl,-z,defs` (the loader is not a
/// link input). On the target the exported name is a weak alias, so the dynamic lookup
/// prefers the loader's strong copy and a DSO's general-dynamic TLS is grown on the thread
/// instead of being resolved against libc's executable-only DTV.
///
/// # Safety
/// `index` is NULL or points to the two-word `{ module, offset }` TLS descriptor.
unsafe extern "C" fn tls_get_addr_impl(index: *mut usize) -> *mut u8 {
    if index.is_null() {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EFAULT as u16,
        ));
        return core::ptr::null_mut();
    }
    // SAFETY: the caller passes the ABI descriptor; both words are readable.
    let module = unsafe { *index };
    // SAFETY: the offset is the second descriptor word.
    let offset = unsafe { *index.add(1) };
    raven_libc_thread::tls_access::tls_get_addr(&SysKernel, module, offset) as *mut u8
}

/// The host build keeps the strong export; the target export is the weak alias below.
#[cfg(not(target_os = "none"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __tls_get_addr(index: *mut usize) -> *mut u8 {
    // SAFETY: the caller contract is [`tls_get_addr_impl`]'s.
    unsafe { tls_get_addr_impl(index) }
}

/// The target's weak `__tls_get_addr` alias.
///
/// A weak definition still satisfies the link (`-z defs`), but the loader's strong copy wins
/// the runtime symbol lookup: with the loader's `dynamic_weak` default a weak hit is not
/// final, so `symlook_default` keeps searching and prefers the strong definition
/// (raven-libc-elf `scope::symlook_default`). The alias keeps the same body, so a static
/// binary without a loader still resolves its own references.
#[cfg(target_os = "none")]
mod weak_tls_get_addr {
    use super::tls_get_addr_impl;

    #[cfg(target_arch = "x86_64")]
    core::arch::global_asm!(
        ".globl __tls_get_addr",
        ".type __tls_get_addr,@function",
        "__tls_get_addr:",
        "jmp {implementation}",
        ".size __tls_get_addr, .-__tls_get_addr",
        implementation = sym tls_get_addr_impl,
    );

    #[cfg(target_arch = "aarch64")]
    core::arch::global_asm!(
        ".weak __tls_get_addr",
        ".type __tls_get_addr,%function",
        "__tls_get_addr:",
        "b {implementation}",
        ".size __tls_get_addr, .-__tls_get_addr",
        implementation = sym tls_get_addr_impl,
    );

    #[cfg(target_arch = "riscv64")]
    core::arch::global_asm!(
        ".weak __tls_get_addr",
        ".type __tls_get_addr,@function",
        "__tls_get_addr:",
        "tail {implementation}",
        ".size __tls_get_addr, .-__tls_get_addr",
        implementation = sym tls_get_addr_impl,
    );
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
