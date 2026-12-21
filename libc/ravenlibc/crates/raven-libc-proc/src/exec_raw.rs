// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native `PROC_EXEC` (`0x6a`) for the libc `execve`/`execv` path.
//!
//! The image is read through the shared `raven-spawn` reader with bounded staging: a `#!` script
//! is staged only to its first line and an ELF only through its last loadable file byte. The
//! kernel is given the user image pointer and the path/argv/envp/CLOEXEC request. The kernel
//! copies only the ELF headers and streams the `PT_LOAD` segments; this module never builds a
//! kernel-side image copy.
//!
//! Shell-script dispatch follows FreeBSD `sys/kern/imgact_shell.c::exec_shell_imgact`: the
//! interpreter name and one optional argument string are taken from the first line, followed by
//! the script path and the original arguments after `argv[0]`.

use alloc::vec::Vec;

#[cfg(target_os = "none")]
use raven_abi::types::Handle;

#[cfg(target_os = "none")]
use crate::errors::E2BIG;
use crate::errors::{EFBIG, EINVAL, ENAMETOOLONG, ENOENT, ENOEXEC, Errno};
#[cfg(target_os = "none")]
use crate::exec_request::encode_file_request;
#[cfg(target_os = "none")]
use crate::request::ExecRequest;

/// Raw `proc_exec(request) -> 0` number (the ABI crate is reviewer-owned).
pub const PROC_EXEC: usize = 0x6a;
/// Maximum argv or envp entries, matching the kernel.
#[cfg(target_os = "none")]
const MAX_ARG_COUNT: usize = 4096;
/// Maximum combined argv/envp string bytes, matching the kernel.
#[cfg(target_os = "none")]
const MAX_ARG_BYTES: usize = 128 * 1024;
/// Maximum path bytes, matching the kernel.
const MAX_PATH: usize = 4096;

/// Execute one backend [`ExecRequest`] through `PROC_EXEC`.
///
/// On success the kernel replaces the caller and this function does not return. A failure is a
/// positive `errno` and leaves the caller's image untouched.
#[cfg(target_os = "none")]
pub fn exec(request: &ExecRequest) -> Errno {
    let mut owned = false;
    let mut file = if request.fd_handle != u32::MAX {
        Handle(request.fd_handle)
    } else {
        let path = match core::str::from_utf8(&request.path) {
            Ok(path) if !path.is_empty() => path,
            _ => return EINVAL,
        };
        match raven_spawn::open_exec_file(path) {
            Ok(handle) => {
                owned = true;
                handle
            }
            Err(error) => return spawn_errno(error),
        }
    };
    let fail = |owned: bool, file: Handle, error: Errno| -> Errno {
        if owned {
            raven_spawn::close_exec_file(file);
        }
        error
    };
    let mut argv = request.argv.clone();
    let mut prefix = [0u8; raven_spawn::SHEBANG_STAGE];
    let prefix_len = match raven_spawn::read_file_prefix(file, &mut prefix) {
        Ok(length) => length,
        Err(error) => return fail(owned, file, spawn_errno(error)),
    };
    if prefix.get(..2) == Some(b"#!") {
        if request.path.is_empty() || request.path.len() > MAX_PATH {
            return fail(owned, file, ENOEXEC);
        }
        let shebang = match parse_shebang(prefix.get(..prefix_len).unwrap_or(&[])) {
            Ok(Some(shebang)) => shebang,
            Ok(None) | Err(ENOEXEC) => return fail(owned, file, ENOEXEC),
            Err(error) => return fail(owned, file, error),
        };
        let interp = match interpreter_path(&shebang.interpreter, &request.cwd) {
            Ok(path) => path,
            Err(error) => return fail(owned, file, error),
        };
        let Ok(interp_path) = core::str::from_utf8(&interp) else {
            return fail(owned, file, ENOEXEC);
        };
        let interp_file = match raven_spawn::open_exec_file(interp_path) {
            Ok(handle) => handle,
            Err(error) => return fail(owned, file, spawn_errno(error)),
        };
        let mut interp_prefix = [0u8; raven_spawn::SHEBANG_STAGE];
        let interp_len = match raven_spawn::read_file_prefix(interp_file, &mut interp_prefix) {
            Ok(length) => length,
            Err(error) => {
                raven_spawn::close_exec_file(interp_file);
                return fail(owned, file, spawn_errno(error));
            }
        };
        match parse_shebang(interp_prefix.get(..interp_len).unwrap_or(&[])) {
            Ok(None) => {}
            // FreeBSD refuses a script as the interpreter of a script.
            Ok(Some(_)) | Err(ENOEXEC) => {
                raven_spawn::close_exec_file(interp_file);
                return fail(owned, file, ENOEXEC);
            }
            Err(error) => {
                raven_spawn::close_exec_file(interp_file);
                return fail(owned, file, error);
            }
        }
        if owned {
            raven_spawn::close_exec_file(file);
        }
        file = interp_file;
        owned = true;
        argv = shebang_argv(&shebang, &request.path, &request.argv);
    }
    if request.path.len() > MAX_PATH {
        return fail(owned, file, ENAMETOOLONG);
    }
    if argv.len() > MAX_ARG_COUNT || request.envp.len() > MAX_ARG_COUNT {
        return fail(owned, file, E2BIG);
    }
    let mut strings = Vec::new();
    let mut argv_offsets = Vec::new();
    if let Err(error) = pack(&mut strings, &argv, &mut argv_offsets) {
        return fail(owned, file, error);
    }
    let mut env_offsets = Vec::new();
    if let Err(error) = pack(&mut strings, &request.envp, &mut env_offsets) {
        return fail(owned, file, error);
    }
    if strings.len() > MAX_ARG_BYTES {
        return fail(owned, file, E2BIG);
    }
    let base = strings.as_ptr() as u64;
    let argv: Vec<u64> = argv_offsets
        .iter()
        .map(|offset| base.saturating_add(*offset))
        .collect();
    let envp: Vec<u64> = env_offsets
        .iter()
        .map(|offset| base.saturating_add(*offset))
        .collect();
    let mut close = close_handles(&request.close_list);
    if owned {
        let handle = u64::from(file.0);
        if !close.contains(&handle) {
            close.push(handle);
        }
    }
    let kernel = encode_file_request(
        file.0,
        [
            0,
            0,
            request.path.as_ptr() as u64,
            request.path.len() as u64,
            argv.as_ptr() as u64,
            argv.len() as u64,
            envp.as_ptr() as u64,
            envp.len() as u64,
            close.as_ptr() as u64,
            close.len() as u64,
        ],
        &request.cwd,
    );
    let result = match raven_libc_sys::sys::proc_exec(&kernel) {
        Ok(_) => 0,
        Err(error) => i32::from(error.0),
    };
    if result != 0 {
        fail(owned, file, result)
    } else {
        0
    }
}

/// One parsed shell-script header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shebang {
    /// Interpreter name as written after `#!`.
    pub interpreter: Vec<u8>,
    /// The optional single argument string on the first line.
    pub argument: Option<Vec<u8>>,
}

/// Parse a FreeBSD `#!` header from the staged image prefix.
///
/// The interpreter name ends at the first space, tab, newline or NUL. The remainder of the line
/// is one optional argument string with trailing blanks removed, matching
/// `imgact_shell.c::exec_shell_imgact`.
pub fn parse_shebang(image: &[u8]) -> Result<Option<Shebang>, Errno> {
    if !image.starts_with(b"#!") {
        return Ok(None);
    }
    let mut index = 2usize;
    while matches!(image.get(index), Some(&b' ') | Some(&b'\t')) {
        index = index.saturating_add(1);
    }
    let start = index;
    while let Some(byte) = image.get(index)
        && *byte != b' '
        && *byte != b'\t'
        && *byte != b'\n'
        && *byte != 0
    {
        index = index.saturating_add(1);
    }
    if start == index {
        return Err(ENOEXEC);
    }
    if index.saturating_sub(start) >= MAX_PATH {
        return Err(ENAMETOOLONG);
    }
    let interpreter = image.get(start..index).ok_or(ENOEXEC)?.to_vec();
    while matches!(image.get(index), Some(&b' ') | Some(&b'\t')) {
        index = index.saturating_add(1);
    }
    let option_start = index;
    while let Some(byte) = image.get(index)
        && *byte != b'\n'
        && *byte != 0
    {
        index = index.saturating_add(1);
    }
    if index >= image.len() {
        return Err(ENOEXEC);
    }
    let mut option_end = index;
    while option_end > option_start
        && matches!(
            image.get(option_end.saturating_sub(1)),
            Some(&b' ') | Some(&b'\t')
        )
    {
        option_end = option_end.saturating_sub(1);
    }
    let argument = if option_end > option_start {
        image.get(option_start..option_end).map(<[u8]>::to_vec)
    } else {
        None
    };
    Ok(Some(Shebang {
        interpreter,
        argument,
    }))
}

/// Build the interpreter argument vector for one script.
///
/// `argv[0]` of the original call is replaced by the interpreter, the optional header argument
/// follows, then the script path and every original argument after `argv[0]`.
pub fn shebang_argv(shebang: &Shebang, script: &[u8], argv: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    out.push(shebang.interpreter.clone());
    if let Some(argument) = &shebang.argument {
        out.push(argument.clone());
    }
    out.push(script.to_vec());
    out.extend(argv.iter().skip(1).cloned());
    out
}

/// Resolve an interpreter name against the caller's working directory.
#[cfg(target_os = "none")]
fn interpreter_path(name: &[u8], cwd: &[u8]) -> Result<Vec<u8>, Errno> {
    if name.starts_with(b"/") {
        return Ok(name.to_vec());
    }
    if cwd.is_empty() || !cwd.starts_with(b"/") {
        return Err(ENOEXEC);
    }
    let mut path = cwd.to_vec();
    if !path.ends_with(b"/") {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    Ok(path)
}

/// The kernel's deduplicated handle word list.
pub fn close_handles(handles: &[u32]) -> Vec<u64> {
    let mut out = Vec::new();
    for handle in handles {
        let word = u64::from(*handle);
        if !out.contains(&word) {
            out.push(word);
        }
    }
    out
}

/// The bounded staged length for one header prefix.
pub fn staged_exec_image(header: &[u8], file_size: u64) -> Result<usize, Errno> {
    raven_spawn::staged_image_len(header, file_size).map_err(spawn_errno)
}

fn spawn_errno(error: raven_spawn::SpawnError) -> Errno {
    use raven_spawn::SpawnError;
    match error {
        SpawnError::Sys(error) => i32::from(error.0),
        SpawnError::NotFound | SpawnError::FileNotFound => ENOENT,
        SpawnError::BadElf(_) | SpawnError::HasInterpreter => ENOEXEC,
        SpawnError::BadCwd => EINVAL,
        SpawnError::TooLarge => EFBIG,
    }
}

#[cfg(target_os = "none")]
fn pack(strings: &mut Vec<u8>, list: &[Vec<u8>], offsets: &mut Vec<u64>) -> Result<(), Errno> {
    offsets
        .try_reserve(list.len())
        .map_err(|_| crate::errors::ENOMEM)?;
    for item in list {
        let offset = u64::try_from(strings.len()).map_err(|_| E2BIG)?;
        let next = strings
            .len()
            .checked_add(item.len())
            .and_then(|value| value.checked_add(1))
            .ok_or(E2BIG)?;
        if next > MAX_ARG_BYTES {
            return Err(E2BIG);
        }
        strings.extend_from_slice(item);
        strings.push(0);
        offsets.push(offset);
    }
    Ok(())
}

#[cfg(test)]
#[path = "exec_raw_ut.rs"]
mod tests;
