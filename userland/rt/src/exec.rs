// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `execve(2)` and the raw `PROC_EXEC` request.
//!
//! `execve` resolves the path against the working directory and submits the native handle
//! returned by `raven_spawn::open_exec_file`. The kernel loads the ELF from that description.
//! `exec_image` retains the legacy caller-owned byte buffer. Success replaces the caller.

#![allow(unsafe_code)] // the raw syscall and the user-pointer request

use alloc_crate::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;

use crate::sys::syscall1;

/// Largest image the kernel copy loader accepts.
pub const MAX_EXEC_IMAGE: usize = 1024 * 1024;
/// Raw `proc_exec(request) -> 0` number (the ABI crate is reviewer-owned).
pub const PROC_EXEC: usize = 0x6a;
/// Maximum argv or envp entries.
pub const MAX_ARG_COUNT: usize = 4096;
/// Maximum combined argv/envp string bytes.
pub const MAX_ARG_BYTES: usize = 128 * 1024;
/// Maximum path bytes carried as `AT_EXECFN`.
pub const MAX_PATH: usize = 4096;
#[cfg(all(feature = "alloc", any(target_os = "none", target_os = "ravenbsd")))]
/// `PROC_EXEC` flag: the extension carries a working directory.
const EXEC_FLAG_CWD: u64 = 0x1;
#[cfg(all(feature = "alloc", any(target_os = "none", target_os = "ravenbsd")))]
/// `PROC_EXEC` flag: `image` is a held native scheme-file handle and `image_len` is zero.
const EXEC_FLAG_FILE: u64 = 0x2;

/// The 104-byte file request: the legacy 88-byte base plus the cwd extension.
#[cfg(all(feature = "alloc", any(target_os = "none", target_os = "ravenbsd")))]
#[repr(C)]
struct FileExecRequest {
    image: u64,
    image_len: u64,
    path: u64,
    path_len: u64,
    argv: u64,
    argc: u64,
    envp: u64,
    envc: u64,
    close_list: u64,
    close_count: u64,
    flags: u64,
    cwd: u64,
    cwd_len: u64,
}

#[cfg(all(feature = "alloc", any(target_os = "none", target_os = "ravenbsd")))]
const _: () = assert!(core::mem::size_of::<FileExecRequest>() == 104);

/// The legacy `exec_image` base request, without any optional extensions.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ExecRequest {
    /// User pointer to the ELF image.
    pub image: u64,
    /// Image length.
    pub image_len: u64,
    /// User pointer to the path bytes.
    pub path: u64,
    /// Path length.
    pub path_len: u64,
    /// User pointer to an array of `argc` string pointers.
    pub argv: u64,
    /// Argument count.
    pub argc: u64,
    /// User pointer to an array of `envc` string pointers.
    pub envp: u64,
    /// Environment count.
    pub envc: u64,
    /// User pointer to an array of `close_count` `u64` handle values.
    pub close_list: u64,
    /// Handles to close before the new image starts.
    pub close_count: u64,
    /// Zero for this caller-image form without a working directory.
    pub flags: u64,
}

const _: () = assert!(core::mem::size_of::<ExecRequest>() == 88);

/// Execute a held ELF. The libc pathname wrapper separately supports a shebang retry.
///
/// # Errors
/// [`Errno`] from opening the file, packing the request or [`PROC_EXEC`].
/// A failed attempt closes the temporary handle. On success the kernel retires it.
#[cfg(all(feature = "alloc", any(target_os = "none", target_os = "ravenbsd")))]
pub fn execve(path: &[u8], argv: &[&[u8]], envp: &[&[u8]], close: &[Handle]) -> Result<(), Errno> {
    let path_text = core::str::from_utf8(path).map_err(|_| Errno::EINVAL)?;
    if path.is_empty() {
        return Err(Errno::EINVAL);
    }
    let cwd = crate::fs::cwd();
    let resolved = crate::fs::resolve_with_pwd(path_text, &cwd);
    let file = raven_spawn::open_exec_file(&resolved).map_err(spawn_errno)?;
    let result = exec_file_handle(file, path, argv, envp, close, cwd.as_bytes());
    if result.is_err() {
        raven_spawn::close_exec_file(file);
    }
    result
}

/// Execute from a held open file through the file-based `PROC_EXEC` request.
#[cfg(all(feature = "alloc", any(target_os = "none", target_os = "ravenbsd")))]
fn exec_file_handle(
    file: Handle,
    path: &[u8],
    argv: &[&[u8]],
    envp: &[&[u8]],
    close: &[Handle],
    cwd: &[u8],
) -> Result<(), Errno> {
    use raven_abi::exec::{EXEC_FD_RELEASE, EXEC_FD_UNLOCK, EXEC_FLAG_FD_ACTIONS};
    if path.len() > MAX_PATH {
        return Err(Errno::ENAMETOOLONG);
    }
    if argv.len() > MAX_ARG_COUNT || envp.len() > MAX_ARG_COUNT {
        return Err(Errno::E2BIG);
    }
    let mut strings = Vec::new();
    let mut argv_offsets = Vec::new();
    pack(&mut strings, argv, &mut argv_offsets)?;
    let mut env_offsets = Vec::new();
    pack(&mut strings, envp, &mut env_offsets)?;
    if strings.len() > MAX_ARG_BYTES {
        return Err(Errno::E2BIG);
    }
    let base = strings.as_ptr() as u64;
    let argv_ptrs: Vec<u64> = argv_offsets
        .iter()
        .map(|offset| base.saturating_add(*offset))
        .collect();
    let env_ptrs: Vec<u64> = env_offsets
        .iter()
        .map(|offset| base.saturating_add(*offset))
        .collect();
    let mut closes: Vec<u64> = close
        .iter()
        .map(|handle| u64::from(handle.0) | EXEC_FD_RELEASE | EXEC_FD_UNLOCK)
        .collect();
    let owned = u64::from(file.0);
    closes.push(owned | EXEC_FD_RELEASE);
    let request = FileExecRequest {
        image: owned,
        image_len: 0,
        path: path.as_ptr() as u64,
        path_len: path.len() as u64,
        argv: argv_ptrs.as_ptr() as u64,
        argc: argv_ptrs.len() as u64,
        envp: env_ptrs.as_ptr() as u64,
        envc: env_ptrs.len() as u64,
        close_list: closes.as_ptr() as u64,
        close_count: closes.len() as u64,
        flags: EXEC_FLAG_FILE
            | EXEC_FLAG_FD_ACTIONS
            | if cwd.is_empty() { 0 } else { EXEC_FLAG_CWD },
        cwd: cwd.as_ptr() as u64,
        cwd_len: cwd.len() as u64,
    };
    // SAFETY: the request and all referenced buffers are live; the kernel copies and validates
    // every pointer through the fault-safe user-copy layer.
    let result = unsafe { syscall1(PROC_EXEC, &request as *const FileExecRequest as usize) };
    Errno::from_ret(result).map(|_| ())
}

/// Execute an in-memory ELF image.
///
/// # Errors
/// [`Errno`] from the kernel; on success this does not return.
pub fn exec_image(
    image: &[u8],
    path: &[u8],
    argv: &[&[u8]],
    envp: &[&[u8]],
    close: &[Handle],
) -> Result<(), Errno> {
    if image.len() > MAX_EXEC_IMAGE {
        return Err(Errno::EFBIG);
    }
    if path.len() > MAX_PATH {
        return Err(Errno::ENAMETOOLONG);
    }
    if argv.len() > MAX_ARG_COUNT || envp.len() > MAX_ARG_COUNT {
        return Err(Errno::E2BIG);
    }
    let mut strings = Vec::new();
    let mut argv_offsets = Vec::new();
    pack(&mut strings, argv, &mut argv_offsets)?;
    let mut env_offsets = Vec::new();
    pack(&mut strings, envp, &mut env_offsets)?;
    if strings.len() > MAX_ARG_BYTES {
        return Err(Errno::E2BIG);
    }
    let base = strings.as_ptr() as u64;
    let argv_ptrs: Vec<u64> = argv_offsets
        .iter()
        .map(|offset| base.saturating_add(*offset))
        .collect();
    let env_ptrs: Vec<u64> = env_offsets
        .iter()
        .map(|offset| base.saturating_add(*offset))
        .collect();
    let closes: Vec<u64> = close.iter().map(|handle| u64::from(handle.0)).collect();
    let request = ExecRequest {
        image: image.as_ptr() as u64,
        image_len: image.len() as u64,
        path: path.as_ptr() as u64,
        path_len: path.len() as u64,
        argv: argv_ptrs.as_ptr() as u64,
        argc: argv_ptrs.len() as u64,
        envp: env_ptrs.as_ptr() as u64,
        envc: env_ptrs.len() as u64,
        close_list: closes.as_ptr() as u64,
        close_count: closes.len() as u64,
        flags: 0,
    };
    exec_raw(&request)
}

/// Issue one raw `PROC_EXEC` request.
///
/// The kernel validates the pointers and lengths; a malformed request fails with `EFAULT`,
/// `EINVAL`, `E2BIG` or `EFBIG` without touching the calling image.
///
/// # Errors
/// [`Errno`] from the kernel; on success this does not return.
pub fn exec_raw(request: &ExecRequest) -> Result<(), Errno> {
    // SAFETY: the request is a live `#[repr(C)]` value; the kernel reads it through usercopy.
    let result = unsafe { syscall1(PROC_EXEC, request as *const ExecRequest as usize) };
    Errno::from_ret(result).map(|_| ())
}

fn pack(strings: &mut Vec<u8>, list: &[&[u8]], offsets: &mut Vec<u64>) -> Result<(), Errno> {
    offsets.try_reserve(list.len()).map_err(|_| Errno::ENOMEM)?;
    for item in list {
        let offset = u64::try_from(strings.len()).map_err(|_| Errno::E2BIG)?;
        let next = strings
            .len()
            .checked_add(item.len())
            .and_then(|value| value.checked_add(1))
            .ok_or(Errno::E2BIG)?;
        if next > MAX_ARG_BYTES {
            return Err(Errno::E2BIG);
        }
        strings.extend_from_slice(item);
        strings.push(0);
        offsets.push(offset);
    }
    Ok(())
}

#[cfg(all(feature = "alloc", any(target_os = "none", target_os = "ravenbsd")))]
fn spawn_errno(error: raven_spawn::SpawnError) -> Errno {
    use raven_spawn::SpawnError;
    match error {
        SpawnError::Sys(error) => error,
        SpawnError::NotFound | SpawnError::FileNotFound => Errno::ENOENT,
        SpawnError::BadElf(_) | SpawnError::HasInterpreter => Errno::ENOEXEC,
        SpawnError::BadCwd => Errno::EINVAL,
        SpawnError::TooLarge => Errno::EFBIG,
    }
}

#[cfg(test)]
#[path = "exec_ut.rs"]
mod tests;
