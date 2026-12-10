// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `faccessat`.

use super::*;
use raven_libc_platform::platform::AccessCredentials;
use raven_libc_proc::backend::ProcBackend;

/// The caller's real and effective credential snapshots.
///
/// The supplementary groups are shared by both sets, as in FreeBSD `kern_accessat`, which
/// replaces only `cr_uid`/`cr_gid` for the real-id check.
pub(crate) fn access_credentials()
-> Result<(AccessCredentials, AccessCredentials), raven_libc_platform::Errno> {
    let backend = crate::ffi::procbackend::backend();
    let mut groups = [0u32; AccessCredentials::MAX_GROUPS];
    let count = backend
        .getgroups(&mut groups)
        .map_err(proc_errno)?
        .min(groups.len());
    let (uid, euid, _) = backend.getresuid().map_err(proc_errno)?;
    let (gid, egid, _) = backend.getresgid().map_err(proc_errno)?;
    Ok((
        AccessCredentials::from_slice(uid, gid, &groups[..count]),
        AccessCredentials::from_slice(euid, egid, &groups[..count]),
    ))
}

fn proc_errno(code: i32) -> raven_libc_platform::Errno {
    u16::try_from(code)
        .map(raven_libc_platform::Errno)
        .unwrap_or(raven_libc_platform::Errno::EIO)
}

/// Access check relative to `dirfd`.
///
/// # Safety
/// `path` is NUL terminated.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn faccessat(
    dirfd: c_int,
    path: *const c_char,
    mode: c_int,
    flags: c_int,
) -> c_int {
    if path.is_null() {
        return ret::int(Err(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EFAULT as u16,
        )));
    }
    // SAFETY: the caller's C string contract.
    let path = unsafe { crate::ffi::cstr::slice(path) };
    let credentials = access_credentials();
    let (real, effective) = match credentials {
        Ok(pair) => pair,
        Err(error) => {
            return ret::int(Err(raven_libc_abi::errno::Errno(error.0)));
        }
    };
    unit(raven_libc_platform::compat::faccessat(
        global(),
        dirfd,
        path,
        mode,
        flags,
        real,
        effective,
    ))
}
