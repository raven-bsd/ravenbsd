// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native `PROC_EXEC` (`0x6a`) for the libc `execve`/`execv` path.
//!
//! Libc submits a held file to the kernel first, so an ELF needs no userspace prefix read.
//! On `ENOEXEC` a pathname caller can examine a bounded script prefix and resubmit with the
//! held interpreter and script. The kernel checks both descriptions before changing images.
//!
//! Shell-script dispatch follows FreeBSD `sys/kern/imgact_shell.c::exec_shell_imgact`: the
//! interpreter name and one optional argument string are taken from the first line, followed by
//! the script path and the original arguments after `argv[0]`.

use alloc::vec::Vec;

#[cfg(target_os = "none")]
use raven_abi::exec::{EXEC_FD_RELEASE, EXEC_FLAG_FD_ACTIONS};
#[cfg(target_os = "none")]
use raven_abi::types::Handle;

#[cfg(target_os = "none")]
use crate::errors::E2BIG;
use crate::errors::{EFBIG, EINVAL, ENAMETOOLONG, ENOENT, ENOEXEC, ENOMEM, Errno};
use crate::exec_path::{interpreter_argv, try_copy};
#[cfg(target_os = "none")]
use crate::exec_request::{encode_file_request, encode_script_request};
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

#[cfg(target_os = "none")]
struct OpenExecFile(Handle);

#[cfg(target_os = "none")]
impl Drop for OpenExecFile {
    fn drop(&mut self) {
        raven_spawn::close_exec_file(self.0);
    }
}

/// Execute one backend [`ExecRequest`] through `PROC_EXEC`.
///
/// On success the kernel replaces the caller and this function does not return. A failure is a
/// positive `errno` and leaves the caller's image untouched.
#[cfg(target_os = "none")]
pub fn exec(request: &ExecRequest) -> Errno {
    match exec_held(request) {
        Ok(_) => 0,
        Err(error) => error,
    }
}

#[cfg(target_os = "none")]
fn exec_held(request: &ExecRequest) -> Result<usize, Errno> {
    let owned = if request.fd_handle == u32::MAX {
        let path = match core::str::from_utf8(&request.path) {
            Ok(path) if !path.is_empty() => path,
            _ => return Err(EINVAL),
        };
        let resolved = if path.starts_with('/')
            || path
                .split('/')
                .next()
                .is_some_and(|head| head.contains(':'))
        {
            None
        } else {
            Some(interpreter_path(path.as_bytes(), &request.cwd)?)
        };
        let path = resolved
            .as_deref()
            .map(core::str::from_utf8)
            .transpose()
            .map_err(|_| EINVAL)?
            .unwrap_or(path);
        Some(OpenExecFile(
            raven_spawn::open_exec_file(path).map_err(spawn_errno)?,
        ))
    } else {
        None
    };
    let file = owned
        .as_ref()
        .map_or(Handle(request.fd_handle), |file| file.0);
    let mut close = close_handles(&request.close_list)?;
    if owned.is_some() {
        close.push(u64::from(file.0) | EXEC_FD_RELEASE);
    }
    let result = submit_file(request, file, &request.argv, &close, None);
    if result != Err(ENOEXEC) || request.path.is_empty() || request.path.len() > MAX_PATH {
        return result;
    }

    let mut prefix = [0u8; raven_spawn::SHEBANG_STAGE];
    let prefix_len = raven_spawn::read_file_prefix(file, &mut prefix).map_err(spawn_errno)?;
    let prefix = prefix.get(..prefix_len).ok_or(ENOEXEC)?;
    let shebang = parse_shebang(prefix)?.ok_or(ENOEXEC)?;
    let interp = interpreter_path(&shebang.interpreter, &request.cwd)?;
    let path = core::str::from_utf8(&interp).map_err(|_| ENOEXEC)?;
    let interpreter = OpenExecFile(raven_spawn::open_exec_file(path).map_err(spawn_errno)?);
    // The kernel accepts only ELF on the main handle, so there is no recursive script retry.
    let argv = shebang_argv(&shebang, &request.path, &request.argv)?;
    close.push(u64::from(interpreter.0.0) | EXEC_FD_RELEASE);
    submit_file(request, interpreter.0, &argv, &close, Some((file, prefix)))
}

#[cfg(target_os = "none")]
fn submit_file(
    request: &ExecRequest,
    file: Handle,
    argv: &[Vec<u8>],
    close: &[u64],
    script: Option<(Handle, &[u8])>,
) -> Result<usize, Errno> {
    if request.path.len() > MAX_PATH {
        return Err(ENAMETOOLONG);
    }
    if argv.len() > MAX_ARG_COUNT || request.envp.len() > MAX_ARG_COUNT {
        return Err(E2BIG);
    }
    let mut strings = Vec::new();
    let mut argv_offsets = Vec::new();
    pack(&mut strings, argv, &mut argv_offsets)?;
    let mut env_offsets = Vec::new();
    pack(&mut strings, &request.envp, &mut env_offsets)?;
    let base = strings.as_ptr() as u64;
    for pointer in argv_offsets.iter_mut().chain(&mut env_offsets) {
        *pointer = base.checked_add(*pointer).ok_or(E2BIG)?;
    }
    let mut kernel = encode_file_request(
        file.0,
        [
            0,
            0,
            request.path.as_ptr() as u64,
            request.path.len() as u64,
            argv_offsets.as_ptr() as u64,
            argv_offsets.len() as u64,
            env_offsets.as_ptr() as u64,
            env_offsets.len() as u64,
            close.as_ptr() as u64,
            close.len() as u64,
        ],
        &request.cwd,
    );
    kernel[80] |= EXEC_FLAG_FD_ACTIONS as u8;
    let result = if let Some((script, prefix)) = script {
        let request = encode_script_request(kernel, script.0, prefix);
        raven_libc_sys::sys::proc_exec(&request)
    } else {
        raven_libc_sys::sys::proc_exec(&kernel)
    };
    result.map_err(|error| i32::from(error.0))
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
    let interpreter = try_copy(image.get(start..index).ok_or(ENOEXEC)?)?;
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
        image
            .get(option_start..option_end)
            .map(try_copy)
            .transpose()?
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
pub fn shebang_argv(
    shebang: &Shebang,
    script: &[u8],
    argv: &[Vec<u8>],
) -> Result<Vec<Vec<u8>>, Errno> {
    interpreter_argv(
        &shebang.interpreter,
        shebang.argument.as_deref(),
        script,
        argv,
    )
}

/// Resolve an interpreter name against the caller's working directory.
#[cfg(target_os = "none")]
fn interpreter_path(name: &[u8], cwd: &[u8]) -> Result<Vec<u8>, Errno> {
    if name.starts_with(b"/") {
        return try_copy(name);
    }
    if cwd.is_empty() || !cwd.starts_with(b"/") {
        return Err(ENOEXEC);
    }
    let mut path = Vec::new();
    path.try_reserve_exact(cwd.len().saturating_add(name.len()).saturating_add(1))
        .map_err(|_| ENOMEM)?;
    path.extend_from_slice(cwd);
    if !path.ends_with(b"/") {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    Ok(path)
}

/// The kernel's deduplicated handle word list.
pub fn close_handles(handles: &[u64]) -> Result<Vec<u64>, Errno> {
    let mut out = Vec::new();
    // Reserve room for the pathname and the optional script interpreter.
    out.try_reserve_exact(handles.len().saturating_add(2))
        .map_err(|_| ENOMEM)?;
    for handle in handles {
        let word = *handle;
        if !out.contains(&word) {
            out.push(word);
        }
    }
    Ok(out)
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
        strings
            .try_reserve(next.saturating_sub(strings.len()))
            .map_err(|_| ENOMEM)?;
        strings.extend_from_slice(item);
        strings.push(0);
        offsets.push(offset);
    }
    Ok(())
}

#[cfg(test)]
#[path = "exec_raw_ut.rs"]
mod tests;
