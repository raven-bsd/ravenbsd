// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `setrlimit(2)`.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use core::ffi::c_int;

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use raven_libc_abi::errno::{EFAULT, Errno};
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use raven_libc_abi::structs::Rlimit;

use raven_libc_abi::generated::resource::RLIMIT_NOFILE;

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use raven_libc_proc::syscall_backend::PROC_SETRLIMIT;

/// The libc fd table mirror of an effective `RLIMIT_NOFILE` pair.
///
/// Returns `None` for every other resource. The table words are `u32`; an infinite or
/// oversized kernel value clamps to `u32::MAX`, which `set_nofile_limits` caps to the table's
/// representable hard limit.
fn nofile_mirror(resource: i32, soft: u64, hard: u64) -> Option<(u32, u32)> {
    if resource != RLIMIT_NOFILE {
        return None;
    }
    Some((
        u32::try_from(soft).unwrap_or(u32::MAX),
        u32::try_from(hard).unwrap_or(u32::MAX),
    ))
}

/// Write one resource limit.
///
/// # Safety
/// `limit` points to a readable `struct rlimit`.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setrlimit(resource: c_int, limit: *const Rlimit) -> c_int {
    if limit.is_null() {
        return crate::ffi::ret::int(Err(Errno(EFAULT as u16)));
    }
    // SAFETY: the caller's readable `struct rlimit` was checked non-null above.
    let value = unsafe { &*limit };
    // SAFETY: both values are scalar u64 words; the kernel applies the soft<=hard,
    // hard-raise-privilege and EINVAL rules and returns the errno.
    let raw = unsafe {
        raven_libc_sys::arch::syscall3(
            PROC_SETRLIMIT,
            usize::try_from(resource).unwrap_or(usize::MAX),
            usize::try_from(value.rlim_cur).unwrap_or(usize::MAX),
            usize::try_from(value.rlim_max).unwrap_or(usize::MAX),
        )
    };
    match raven_libc_sys::errno::ret(raw) {
        Ok(_) => {
            if let Some((soft, hard)) = nofile_mirror(resource, value.rlim_cur, value.rlim_max) {
                crate::ffi::platform::global().set_nofile_limits(soft, hard);
            }
            0
        }
        Err(error) => crate::ffi::ret::int(Err(crate::ffi::map_proc::error(i32::from(error.0)))),
    }
}

#[cfg(test)]
#[path = "setrlimit_ut.rs"]
mod tests;
