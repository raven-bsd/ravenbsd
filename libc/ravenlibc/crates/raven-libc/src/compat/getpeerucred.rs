// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getpeerucred`: the Solaris peer-credential query that dovecot and gnupg
//! probe for.
//!
//! The behaviour is a clean-room implementation over the Raven
//! `duplex_peercred` primitive (`kernel/src/syscall/duplex.rs`), which returns
//! the peer pid, uid and gid of a connected local-domain endpoint.  Illumos
//! `usr/src/lib/libc/port/sys/getpeerucred.c` (CDDL) was read for the
//! allocation/query/free contract only; no expression is copied.  The opaque
//! object's accessors are `static inline` in `<sys/ucred.h>`: the kernel,
//! not a user program, writes the record, so the field reads need no exported
//! trampoline and the K4 archive rule leaves this member one C text symbol.

use core::ffi::{c_int, c_void};

use raven_libc_abi::errno::{EFAULT, ENOMEM, Errno};

use super::{fail, malloc, set_errno};

/// Raw `duplex_peercred(handle: u32, out: *mut DuplexCred) -> 0` (K210).
const DUPLEX_PEERCRED: usize = 0x114;
/// Bytes of the kernel credential record.
const CRED_BYTES: usize = 16;

/// The kernel credential record.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DuplexCred {
    pub pid: u64,
    pub uid: u32,
    pub gid: u32,
}

const _: () = assert!(core::mem::size_of::<DuplexCred>() == CRED_BYTES);

/// The user-visible `ucred_t`; the field order is the `<sys/ucred.h>` contract.
#[repr(C)]
pub struct ucred {
    pub pid: c_int,
    pub uid: u32,
    pub gid: u32,
}

const _: () = assert!(core::mem::size_of::<ucred>() == 12);

/// Allocate and fill a credential object from the kernel record.
///
/// # Safety
/// `malloc` is the libc allocator; the result is either null or a live object.
pub(crate) unsafe fn allocate(cred: DuplexCred) -> *mut ucred {
    // SAFETY: the allocation is exactly one `ucred`.
    let pointer = unsafe { malloc(core::mem::size_of::<ucred>()) }.cast::<ucred>();
    if pointer.is_null() {
        return pointer;
    }
    // SAFETY: the allocation is a live, aligned `ucred`.
    unsafe {
        pointer.write(ucred {
            pid: c_int::try_from(cred.pid).unwrap_or(-1),
            uid: cred.uid,
            gid: cred.gid,
        });
    }
    pointer
}

/// The peer credentials of `fd`.
///
/// # Safety
/// `ucp` points to a writable `ucred_t *`; a non-null `*ucp` is a live object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpeerucred(fd: c_int, ucp: *mut *mut ucred) -> c_int {
    if ucp.is_null() {
        crate::ffi::errno::set(Errno::from_generated(EFAULT));
        return -1;
    }
    // SAFETY: the caller supplied a writable pointer slot.
    let supplied = unsafe { *ucp };
    let created = supplied.is_null();
    let pointer = if created {
        // SAFETY: the allocator contract; a null result is checked below.
        unsafe { malloc(core::mem::size_of::<ucred>()) }.cast::<ucred>()
    } else {
        supplied
    };
    if pointer.is_null() {
        return fail(Errno::from_generated(ENOMEM));
    }
    let handle = match crate::ffi::platform::global().get(fd) {
        Ok(reference) => reference.handle(),
        Err(error) => {
            if created {
                // SAFETY: the object came from `malloc` and has not escaped.
                unsafe { super::free(pointer.cast::<c_void>()) };
            }
            unsafe { set_errno(i32::from(error.0)) };
            return -1;
        }
    };
    let mut cred = DuplexCred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    // SAFETY: `cred` is a live 16-byte record and the kernel writes exactly that size.
    let raw = unsafe {
        raven_libc_sys::arch::syscall2(
            DUPLEX_PEERCRED,
            handle.0 as usize,
            (&mut cred as *mut DuplexCred) as usize,
        )
    };
    if let Err(error) = raven_libc_sys::errno::ret(raw) {
        if created {
            // SAFETY: the object came from `malloc` and has not escaped.
            unsafe { super::free(pointer.cast::<c_void>()) };
        }
        unsafe { set_errno(i32::from(error.0)) };
        return -1;
    }
    // SAFETY: `pointer` is a live object of this layout.
    unsafe {
        pointer.write(ucred {
            pid: c_int::try_from(cred.pid).unwrap_or(-1),
            uid: cred.uid,
            gid: cred.gid,
        });
    }
    // SAFETY: the caller supplied a writable pointer slot.
    unsafe { *ucp = pointer };
    0
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "getpeerucred_ut.rs"]
mod tests;
