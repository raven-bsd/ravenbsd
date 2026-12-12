// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Safe process-credential wrappers over the P2a syscall seam.
//!
//! The raw calls live in `raven-rt` because the tool crates are `#![forbid(unsafe_code)]`. The
//! public surface is scalar ids and caller-owned slices only; the kernel validates the range and
//! never writes more than the caller supplied.

use raven_abi::errno::Errno;
use raven_abi::types::Handle;

/// Kernel supplementary-group limit.
pub const MAX_GROUPS: usize = 16;

/// Raw `proc_cred_info(out, count)`.
#[cfg(target_os = "none")]
const PROC_CRED_INFO: usize = 0x3C;
/// Raw `proc_setcred_ex(which, a, b, c, groups, count)`.
#[cfg(target_os = "none")]
const PROC_SETCRED_EX: usize = 0x3B;
/// Raw `proc_getgroups(out, size)`.
#[cfg(target_os = "none")]
const PROC_GETGROUPS: usize = 0x3D;
/// Raw `proc_chroot(path, len)`.
#[cfg(target_os = "none")]
const PROC_CHROOT: usize = 0x0D;
/// Raw `proc_set_command(proc, name, len)`.
#[cfg(target_os = "none")]
const PROC_SET_COMMAND: usize = 0x45;
/// Maximum command-name bytes the kernel stores.
pub const MAX_COMMAND: usize = 256;

/// Set the command name the kernel reports for `handle`.
///
/// The handle must be `SELF_PROC` or a process handle with `ADMIN`. Names longer than
/// [`MAX_COMMAND`] are rejected with `ENAMETOOLONG`; the kernel truncates at a UTF-8 boundary.
///
/// # Errors
/// [`Errno`] from `PROC_SET_COMMAND`; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn set_command(handle: Handle, command: &str) -> Result<(), Errno> {
    if command.len() > MAX_COMMAND {
        return Err(Errno::ENAMETOOLONG);
    }
    // SAFETY: `command` is a live caller-owned byte slice; the kernel validates the handle and
    // reads exactly `command.len()` bytes through usercopy.
    let result = unsafe {
        crate::sys::syscall3(
            PROC_SET_COMMAND,
            handle.0 as usize,
            command.as_ptr() as usize,
            command.len(),
        )
    };
    Errno::from_ret(result).map(|_| ())
}

/// Set a command name; `ENOSYS` on the host.
///
/// # Errors
/// [`Errno::ENOSYS`].
#[cfg(not(target_os = "none"))]
pub fn set_command(_handle: Handle, _command: &str) -> Result<(), Errno> {
    Err(Errno::ENOSYS)
}

/// The six credential words returned by `PROC_CRED_INFO`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Credentials {
    /// Real user id.
    pub uid: u32,
    /// Effective user id.
    pub euid: u32,
    /// Saved user id.
    pub suid: u32,
    /// Real group id.
    pub gid: u32,
    /// Effective group id.
    pub egid: u32,
    /// Saved group id.
    pub sgid: u32,
}

impl Credentials {
    /// The effective uid.
    #[must_use]
    pub const fn euid(self) -> u32 {
        self.euid
    }

    /// The effective gid.
    #[must_use]
    pub const fn egid(self) -> u32 {
        self.egid
    }
}

#[cfg(any(target_os = "none", test))]
fn decode_credentials(words: [u64; 6]) -> Credentials {
    // The kernel stores these as u64 words but every id is a u32 value.
    let value = |index: usize| -> u32 {
        words
            .get(index)
            .copied()
            .and_then(|word| u32::try_from(word).ok())
            .unwrap_or(0)
    };
    Credentials {
        uid: value(0),
        euid: value(1),
        suid: value(2),
        gid: value(3),
        egid: value(4),
        sgid: value(5),
    }
}

/// Read the caller's real, effective and saved ids.
///
/// # Errors
/// [`Errno`] from `PROC_CRED_INFO`; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn credentials() -> Result<Credentials, Errno> {
    let mut words = [0u64; 6];
    // SAFETY: `words` is a live six-word array and the kernel writes exactly six u64 values.
    let result =
        unsafe { crate::sys::syscall2(PROC_CRED_INFO, words.as_mut_ptr() as usize, words.len()) };
    Errno::from_ret(result)?;
    Ok(decode_credentials(words))
}

/// Read the caller's real, effective and saved ids.
///
/// # Errors
/// [`Errno::ENOSYS`] on the host.
#[cfg(not(target_os = "none"))]
pub fn credentials() -> Result<Credentials, Errno> {
    Err(Errno::ENOSYS)
}

/// Read the caller's supplementary groups.
///
/// A zero-length `out` returns the stored count without writing. A non-empty `out` must be at
/// least as large as the stored count; the returned count is the number of entries written.
///
/// # Errors
/// [`Errno`] from `PROC_GETGROUPS`; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn groups(out: &mut [u32]) -> Result<usize, Errno> {
    // SAFETY: `out` is a live caller-owned slice; a zero length only queries the count.
    let result =
        unsafe { crate::sys::syscall2(PROC_GETGROUPS, out.as_mut_ptr() as usize, out.len()) };
    Errno::from_ret(result)
}

/// Read the caller's supplementary groups.
///
/// # Errors
/// [`Errno::ENOSYS`] on the host.
#[cfg(not(target_os = "none"))]
pub fn groups(_out: &mut [u32]) -> Result<usize, Errno> {
    Err(Errno::ENOSYS)
}

/// Change the process root to `path` (must resolve to a directory).
///
/// # Errors
/// [`Errno`] from `PROC_CHROOT`; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn chroot(path: &str) -> Result<(), Errno> {
    // SAFETY: PROC_CHROOT takes the scalar path pointer and length; the kernel validates them.
    let result = unsafe { crate::sys::syscall2(PROC_CHROOT, path.as_ptr() as usize, path.len()) };
    Errno::from_ret(result).map(|_| ())
}

/// Change the process root to `path`; unsupported on the host.
///
/// # Errors
/// [`Errno::ENOSYS`] on the host.
#[cfg(not(target_os = "none"))]
pub fn chroot(_path: &str) -> Result<(), Errno> {
    Err(Errno::ENOSYS)
}

/// Set the caller's real, effective and saved user id.
///
/// # Errors
/// [`Errno`] from `PROC_SETCRED_EX`; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn setresuid(uid: u32) -> Result<(), Errno> {
    setcred(4, uid, uid, uid, &[])
}

/// Set the caller's real, effective and saved user id.
///
/// # Errors
/// [`Errno::ENOSYS`] on the host.
#[cfg(not(target_os = "none"))]
pub fn setresuid(_uid: u32) -> Result<(), Errno> {
    Err(Errno::ENOSYS)
}

/// Set the caller's real, effective and saved user id independently.
///
/// Only a privileged process may change the ids to values it does not already own; the kernel
/// enforces the POSIX rules.
///
/// # Errors
/// [`Errno`] from `PROC_SETCRED_EX`; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn setresuid_ex(real: u32, effective: u32, saved: u32) -> Result<(), Errno> {
    setcred(4, real, effective, saved, &[])
}

/// Set the caller's real, effective and saved user id independently.
///
/// # Errors
/// [`Errno::ENOSYS`] on the host.
#[cfg(not(target_os = "none"))]
pub fn setresuid_ex(_real: u32, _effective: u32, _saved: u32) -> Result<(), Errno> {
    Err(Errno::ENOSYS)
}

/// Set the caller's real, effective and saved group id independently.
///
/// # Errors
/// [`Errno`] from `PROC_SETCRED_EX`; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn setresgid_ex(real: u32, effective: u32, saved: u32) -> Result<(), Errno> {
    setcred(8, real, effective, saved, &[])
}

/// Set the caller's real, effective and saved group id independently.
///
/// # Errors
/// [`Errno::ENOSYS`] on the host.
#[cfg(not(target_os = "none"))]
pub fn setresgid_ex(_real: u32, _effective: u32, _saved: u32) -> Result<(), Errno> {
    Err(Errno::ENOSYS)
}

/// Set the caller's real, effective and saved group id.
///
/// # Errors
/// [`Errno`] from `PROC_SETCRED_EX`; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn setresgid(gid: u32) -> Result<(), Errno> {
    setcred(8, gid, gid, gid, &[])
}

/// Set the caller's real, effective and saved group id.
///
/// # Errors
/// [`Errno::ENOSYS`] on the host.
#[cfg(not(target_os = "none"))]
pub fn setresgid(_gid: u32) -> Result<(), Errno> {
    Err(Errno::ENOSYS)
}

/// Replace the caller's supplementary groups.
///
/// # Errors
/// [`Errno::EINVAL`] for more than [`MAX_GROUPS`] entries; `ENOSYS` on the host.
#[cfg(target_os = "none")]
pub fn setgroups(groups: &[u32]) -> Result<(), Errno> {
    if groups.len() > MAX_GROUPS {
        return Err(Errno::EINVAL);
    }
    setcred(9, 0, 0, 0, groups)
}

/// Replace the caller's supplementary groups.
///
/// # Errors
/// [`Errno::EINVAL`] for more than [`MAX_GROUPS`] entries; `ENOSYS` on the host.
#[cfg(not(target_os = "none"))]
pub fn setgroups(groups: &[u32]) -> Result<(), Errno> {
    if groups.len() > MAX_GROUPS {
        return Err(Errno::EINVAL);
    }
    Err(Errno::ENOSYS)
}

#[cfg(target_os = "none")]
fn setcred(kind: usize, a: u32, b: u32, c: u32, groups: &[u32]) -> Result<(), Errno> {
    // The kernel reads `a`, `b` and `c` as i32; -1 means "leave unchanged", which is not used
    // here because every caller sets all three ids to one value.
    // SAFETY: the kernel validates the credential kind, the scalar ids and the live group slice.
    let result = unsafe {
        crate::sys::syscall6(
            PROC_SETCRED_EX,
            kind,
            a as usize,
            b as usize,
            c as usize,
            groups.as_ptr() as usize,
            groups.len(),
        )
    };
    Errno::from_ret(result).map(|_| ())
}

#[cfg(test)]
#[path = "proc_ut.rs"]
mod tests;
