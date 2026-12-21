// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native `PROC_EXEC` (`0x6a`): same-pid `execve`.
//!
//! The request is a flat structure because six syscall registers cannot carry the image, path,
//! two pointer arrays and the CLOEXEC handle list. Every pointer is copied through the
//! fault-safe user-copy layer; the kernel parses the image, builds the replacement address space
//! and only then switches. The runtime wrapper lives in `userland/rt/src/exec.rs`.

use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::exec::{EXEC_FD_RELEASE, EXEC_FD_UNLOCK, EXEC_FLAG_FD_ACTIONS};
use raven_abi::types::{Handle, Rights};
use raven_usercopy::UserSlice;

use crate::process::exec::{self, MAX_EXEC_IMAGE};
use crate::process::handle::Object;
use crate::syscall::SyscallFrame;
use crate::usercopy::copy_from_user;

/// Raw `proc_exec(request) -> 0` number. The ABI crate is reviewer-owned.
pub const PROC_EXEC: usize = 0x6a;

const REQUEST_BYTES: usize = 88;
/// Extension words appended after the base request when `EXEC_FLAG_CWD` is set.
const EXTENSION_BYTES: usize = 16;
/// `flags` bit 0: the request carries the caller's working directory in the extension words.
const EXEC_FLAG_CWD: u64 = 0x1;
/// `flags` bit 1: `image` is a held scheme-file handle and `image_len` is zero.
///
/// The legacy flags `0` and `EXEC_FLAG_CWD` retain their original caller-image meaning. The
/// file form is opt-in and cannot be confused with an image pointer because both fields are
/// checked before any file lookup.
const EXEC_FLAG_FILE: u64 = 0x2;
/// Three words after the cwd slot identify the held script and its parsed prefix.
const EXEC_FLAG_SCRIPT: u64 = 0x4;
const MAX_CWD: usize = 4096;
const MAX_PATH: usize = 4096;
const MAX_COUNT: usize = 4096;
const MAX_STRING: usize = 64 * 1024;
const MAX_ARG_BYTES: usize = 128 * 1024;
const MAX_HANDLES: usize = 65536;
const ELF_HEADER_BYTES: usize = 64;
const PHDR_BYTES: usize = 56;
const MAX_PHDRS: usize = 64;
/// Header + program headers + `PT_INTERP` only; the image itself stays in user memory.
const MAX_HEADER_BYTES: usize = 64 * 1024;
const PT_INTERP: u32 = 3;

#[derive(Clone, Copy)]
struct Request {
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

impl Request {
    fn parse(pointer: u64) -> Result<Self, Errno> {
        crate::process::fault_in_user_read(pointer, REQUEST_BYTES as u64);
        let mut bytes = [0u8; REQUEST_BYTES];
        copy_from_user(&mut bytes, UserSlice::new(pointer, REQUEST_BYTES as u64)?)?;
        let mut extension = [0u8; EXTENSION_BYTES];
        if word(&bytes, 80) & EXEC_FLAG_CWD != 0 {
            let address = pointer
                .checked_add(REQUEST_BYTES as u64)
                .ok_or(Errno::EFAULT)?;
            crate::process::fault_in_user_read(address, EXTENSION_BYTES as u64);
            copy_from_user(
                &mut extension,
                UserSlice::new(address, EXTENSION_BYTES as u64)?,
            )?;
        }
        Ok(Self::decode(&bytes, &extension))
    }

    /// Decode the base request and the optional cwd extension.
    ///
    /// The base 88-byte layout is unchanged, so an older client that sends `flags = 0` still
    /// works and simply gets no cwd slot on the new stack. The extension is only read when the
    /// `EXEC_FLAG_CWD` bit is set.
    fn decode(bytes: &[u8; REQUEST_BYTES], extension: &[u8; EXTENSION_BYTES]) -> Self {
        let flags = word(bytes, 80);
        let (cwd, cwd_len) = if flags & EXEC_FLAG_CWD != 0 {
            (word(extension, 0), word(extension, 8))
        } else {
            (0, 0)
        };
        Self {
            image: word(bytes, 0),
            image_len: word(bytes, 8),
            path: word(bytes, 16),
            path_len: word(bytes, 24),
            argv: word(bytes, 32),
            argc: word(bytes, 40),
            envp: word(bytes, 48),
            envc: word(bytes, 56),
            close_list: word(bytes, 64),
            close_count: word(bytes, 72),
            flags,
            cwd,
            cwd_len,
        }
    }
}

/// `proc_exec(request)`.
pub fn exec(frame: &SyscallFrame) -> Result<exec::ExecContext, Errno> {
    let _probe = exec::PreparationProbe::arm(frame.rsi);
    let caller = crate::process::current().ok_or(Errno::ESRCH)?;
    let request = Request::parse(frame.rdi)?;
    if request.flags & !(EXEC_FLAG_CWD | EXEC_FLAG_FILE | EXEC_FLAG_SCRIPT | EXEC_FLAG_FD_ACTIONS)
        != 0
        || request.flags & EXEC_FLAG_SCRIPT != 0 && request.flags & EXEC_FLAG_FILE == 0
        || request.flags & EXEC_FLAG_FD_ACTIONS != 0 && request.flags & EXEC_FLAG_FILE == 0
    {
        return Err(Errno::EINVAL);
    }
    if request.path_len > MAX_PATH as u64 {
        return Err(Errno::ENAMETOOLONG);
    }
    if request.argc > MAX_COUNT as u64 || request.envc > MAX_COUNT as u64 {
        return Err(Errno::E2BIG);
    }
    if request.close_count > MAX_HANDLES as u64 {
        return Err(Errno::EINVAL);
    }

    let (header, image_len, file) = if request.flags & EXEC_FLAG_FILE != 0 {
        if request.image_len != 0 {
            return Err(Errno::EINVAL);
        }
        (None, 0usize, Some(exec_file(&caller, request.image)?))
    } else {
        if request.image_len == 0 {
            return Err(Errno::EINVAL);
        }
        if request.image_len > MAX_EXEC_IMAGE as u64 {
            return Err(Errno::EFBIG);
        }
        let image_len = usize::try_from(request.image_len).map_err(|_| Errno::EFBIG)?;
        let header = read_header(request.image, image_len)?;
        (Some(header), image_len, None)
    };

    let path_len = usize::try_from(request.path_len).map_err(|_| Errno::ENAMETOOLONG)?;
    let mut path = Vec::new();
    if path_len != 0 {
        path.try_reserve_exact(path_len)
            .map_err(|_| Errno::ENOMEM)?;
        path.resize(path_len, 0);
        crate::process::fault_in_user_read(request.path, request.path_len);
        copy_from_user(&mut path, UserSlice::new(request.path, request.path_len)?)?;
    }

    let mut total = 0usize;
    let argv = string_array(request.argv, request.argc, &mut total)?;
    let envp = string_array(request.envp, request.envc, &mut total)?;
    let close = close_list(
        request.close_list,
        request.close_count,
        request.flags & EXEC_FLAG_FD_ACTIONS != 0,
    )?;

    // The caller's working directory is userspace state (the platform keeps it, not the
    // kernel), so `execve` passes it with the request. It becomes the new image's
    // `AT_RAVEN_CWD`; an empty value keeps the old default of no slot.
    let cwd_len = usize::try_from(request.cwd_len).map_err(|_| Errno::ENAMETOOLONG)?;
    if cwd_len > MAX_CWD {
        return Err(Errno::ENAMETOOLONG);
    }
    let mut cwd = Vec::new();
    if cwd_len != 0 {
        cwd.try_reserve_exact(cwd_len).map_err(|_| Errno::ENOMEM)?;
        cwd.resize(cwd_len, 0);
        crate::process::fault_in_user_read(request.cwd, request.cwd_len);
        copy_from_user(&mut cwd, UserSlice::new(request.cwd, request.cwd_len)?)?;
        if cwd.first() != Some(&b'/') || cwd.contains(&0) {
            return Err(Errno::EINVAL);
        }
    }

    let census = argv.get(1).is_some_and(|arg| arg == b"fd-count-child")
        && crate::memory::paging::cmdline()
            .split_ascii_whitespace()
            .any(|token| token == "e06-audit");
    let native_before = census.then(|| caller.handles.lock().len());
    let result = if let Some(file) = file {
        let script = if request.flags & EXEC_FLAG_SCRIPT != 0 {
            Some(copy_script(&caller, frame.rdi)?)
        } else {
            None
        };
        exec::replace_image_from_file(&caller, file, script, &path, &argv, &envp, &close, &cwd)
    } else {
        let header = header.ok_or(Errno::ENOEXEC)?;
        exec::replace_image_from_user(
            &caller,
            &header,
            request.image,
            image_len as u64,
            &path,
            &argv,
            &envp,
            &close,
            &cwd,
        )
    };
    if let Some(before) = native_before {
        let after = caller.handles.lock().len();
        let outcome = if result.is_ok() { "commit" } else { "rollback" };
        crate::log::marker_line(format_args!(
            "e06: fd census {outcome} pid={} before={before} after={after} retired={}",
            caller.id,
            before as i64 - after as i64
        ));
    }
    result
}

fn exec_file(caller: &crate::process::Process, word: u64) -> Result<exec::ExecFile, Errno> {
    let handle = Handle(u32::try_from(word).map_err(|_| Errno::EBADF)?);
    let handles = caller.handles.lock();
    match handles.get_with_rights(handle, Rights::NONE) {
        Ok((Object::SchemeFile(file), rights))
            if (rights.contains(Rights::READ) || rights.contains(Rights::EXEC))
                && !rights.contains(Rights::WRITE) =>
        {
            Ok(exec::ExecFile {
                description: file.clone(),
                lineage: handles.lineage_node(handle)?,
                required: if file.execute_only {
                    Rights::EXEC
                } else {
                    Rights::READ
                },
            })
        }
        Ok(_) | Err(Errno::EACCES) => Err(Errno::EBADF),
        Err(error) => Err(error),
    }
}

fn copy_script(caller: &crate::process::Process, request: u64) -> Result<exec::ExecScript, Errno> {
    let address = request
        .checked_add((REQUEST_BYTES + EXTENSION_BYTES) as u64)
        .ok_or(Errno::EFAULT)?;
    let mut bytes = [0; 24];
    crate::process::fault_in_user_read(address, bytes.len() as u64);
    copy_from_user(&mut bytes, UserSlice::new(address, 24)?)?;
    let file = exec_file(caller, word(&bytes, 0))?;
    let pointer = word(&bytes, 8);
    let len = word(&bytes, 16);
    if !(3..=raven_abi::PAGE_SIZE as u64).contains(&len) {
        return Err(Errno::EINVAL);
    }
    let mut prefix = Vec::new();
    prefix
        .try_reserve_exact(len as usize)
        .map_err(|_| Errno::ENOMEM)?;
    prefix.resize(len as usize, 0);
    crate::process::fault_in_user_read(pointer, len);
    copy_from_user(&mut prefix, UserSlice::new(pointer, len)?)?;
    Ok(exec::ExecScript { file, prefix })
}

/// Read the ELF header, the complete program-header table and any `PT_INTERP` string.
///
/// The returned buffer is at most [`MAX_HEADER_BYTES`]; the `PT_LOAD` bytes stay in the caller's
/// image and are streamed by `load_segments_from_user`.
fn read_header(image: u64, image_len: usize) -> Result<Vec<u8>, Errno> {
    if image_len < ELF_HEADER_BYTES {
        return Err(Errno::ENOEXEC);
    }
    crate::process::fault_in_user_read(image, ELF_HEADER_BYTES as u64);
    let mut fixed = [0u8; ELF_HEADER_BYTES];
    copy_from_user(&mut fixed, UserSlice::new(image, ELF_HEADER_BYTES as u64)?)?;
    if !fixed.starts_with(b"\x7fELF") {
        return Err(Errno::ENOEXEC);
    }
    let phoff = header_word(&fixed, 32).ok_or(Errno::ENOEXEC)?;
    let phentsize = header_half(&fixed, 54).ok_or(Errno::ENOEXEC)?;
    let phnum = header_half(&fixed, 56).ok_or(Errno::ENOEXEC)?;
    if usize::from(phentsize) != PHDR_BYTES || phnum == 0 || usize::from(phnum) > MAX_PHDRS {
        return Err(Errno::ENOEXEC);
    }
    let table_len = u64::from(phnum)
        .checked_mul(PHDR_BYTES as u64)
        .ok_or(Errno::ENOEXEC)?;
    let table_end = phoff.checked_add(table_len).ok_or(Errno::ENOEXEC)?;
    if table_end > image_len as u64 {
        return Err(Errno::ENOEXEC);
    }
    if table_end > MAX_HEADER_BYTES as u64 {
        return Err(Errno::EFBIG);
    }
    let mut header = Vec::new();
    let table_end = usize::try_from(table_end).map_err(|_| Errno::EFBIG)?;
    let header_len = table_end.max(ELF_HEADER_BYTES);
    header
        .try_reserve_exact(header_len)
        .map_err(|_| Errno::ENOMEM)?;
    header.resize(header_len, 0);
    header
        .get_mut(..ELF_HEADER_BYTES)
        .ok_or(Errno::ENOEXEC)?
        .copy_from_slice(&fixed);
    let table_len = usize::try_from(table_len).map_err(|_| Errno::EFBIG)?;
    let phoff = usize::try_from(phoff).map_err(|_| Errno::ENOEXEC)?;
    let table = header
        .get_mut(phoff..phoff.saturating_add(table_len))
        .ok_or(Errno::ENOEXEC)?;
    let table_address = image.checked_add(phoff as u64).ok_or(Errno::EFAULT)?;
    crate::process::fault_in_user_read(table_address, table_len as u64);
    copy_from_user(table, UserSlice::new(table_address, table_len as u64)?)?;

    // A static OpenSSH helper has no PT_INTERP; a PIE image names one, and its bytes must be in
    // the header buffer for the parser to return the path.
    let mut index = 0usize;
    while index < usize::from(phnum) {
        let base = phoff
            .checked_add(index.saturating_mul(PHDR_BYTES))
            .ok_or(Errno::ENOEXEC)?;
        let kind = header_u32(&header, base).ok_or(Errno::ENOEXEC)?;
        if kind == PT_INTERP {
            let offset = header_word(&header, base.saturating_add(8)).ok_or(Errno::ENOEXEC)?;
            let len = header_word(&header, base.saturating_add(32)).ok_or(Errno::ENOEXEC)?;
            let end = offset.checked_add(len).ok_or(Errno::ENOEXEC)?;
            if end > image_len as u64 {
                return Err(Errno::ENOEXEC);
            }
            if end > MAX_HEADER_BYTES as u64 {
                return Err(Errno::EFBIG);
            }
            let end = usize::try_from(end).map_err(|_| Errno::EFBIG)?;
            if end > header.len() {
                header
                    .try_reserve(end.saturating_sub(header.len()))
                    .map_err(|_| Errno::ENOMEM)?;
                header.resize(end, 0);
            }
            let start = usize::try_from(offset).map_err(|_| Errno::ENOEXEC)?;
            let length = usize::try_from(len).map_err(|_| Errno::ENOEXEC)?;
            let target = header
                .get_mut(start..start.saturating_add(length))
                .ok_or(Errno::ENOEXEC)?;
            let interp_address = image.checked_add(offset).ok_or(Errno::EFAULT)?;
            crate::process::fault_in_user_read(interp_address, len);
            copy_from_user(target, UserSlice::new(interp_address, len)?)?;
        }
        index = index.saturating_add(1);
    }
    Ok(header)
}

fn header_half(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    Some(u16::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn header_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn header_word(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    Some(u64::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn word(bytes: &[u8], offset: usize) -> u64 {
    let mut value = [0u8; 8];
    if let Some(slice) = bytes.get(offset..offset.saturating_add(8)) {
        value.copy_from_slice(slice);
    }
    u64::from_le_bytes(value)
}

fn raw_word(bytes: &[u8], offset: usize) -> Result<u64, Errno> {
    let end = offset.checked_add(8).ok_or(Errno::E2BIG)?;
    let slice = bytes.get(offset..end).ok_or(Errno::E2BIG)?;
    let mut value = [0u8; 8];
    value.copy_from_slice(slice);
    Ok(u64::from_le_bytes(value))
}

fn string_array(pointer: u64, count: u64, total: &mut usize) -> Result<Vec<Vec<u8>>, Errno> {
    let count = usize::try_from(count).map_err(|_| Errno::E2BIG)?;
    if count == 0 {
        return Ok(Vec::new());
    }
    let bytes_len = count.checked_mul(8).ok_or(Errno::E2BIG)?;
    let mut raw = Vec::new();
    raw.try_reserve_exact(bytes_len)
        .map_err(|_| Errno::ENOMEM)?;
    raw.resize(bytes_len, 0);
    crate::process::fault_in_user_read(pointer, bytes_len as u64);
    copy_from_user(&mut raw, UserSlice::new(pointer, bytes_len as u64)?)?;
    let mut result = Vec::new();
    result.try_reserve(count).map_err(|_| Errno::ENOMEM)?;
    for index in 0..count {
        let offset = index.checked_mul(8).ok_or(Errno::E2BIG)?;
        let string = copy_cstring(raw_word(&raw, offset)?)?;
        *total = total
            .checked_add(string.len().saturating_add(1))
            .ok_or(Errno::E2BIG)?;
        if *total > MAX_ARG_BYTES {
            return Err(Errno::E2BIG);
        }
        result.push(string);
    }
    Ok(result)
}

fn copy_cstring(pointer: u64) -> Result<Vec<u8>, Errno> {
    let mut bytes = Vec::new();
    loop {
        if bytes.len() >= MAX_STRING {
            return Err(Errno::E2BIG);
        }
        let offset = u64::try_from(bytes.len()).map_err(|_| Errno::E2BIG)?;
        let address = pointer.checked_add(offset).ok_or(Errno::EFAULT)?;
        if bytes.is_empty() || address.is_multiple_of(4096) {
            crate::process::fault_in_user_read(address, 1);
        }
        let mut byte = [0u8; 1];
        copy_from_user(&mut byte, UserSlice::new(address, 1)?)?;
        if byte[0] == 0 {
            return Ok(bytes);
        }
        bytes.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        bytes.push(byte[0]);
    }
}

fn close_list(pointer: u64, count: u64, actions: bool) -> Result<exec::ExecCloses, Errno> {
    let count = usize::try_from(count).map_err(|_| Errno::EINVAL)?;
    if count == 0 {
        return Ok(exec::ExecCloses::default());
    }
    let bytes_len = count.checked_mul(8).ok_or(Errno::EINVAL)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(bytes_len)
        .map_err(|_| Errno::ENOMEM)?;
    bytes.resize(bytes_len, 0);
    crate::process::fault_in_user_read(pointer, bytes_len as u64);
    copy_from_user(&mut bytes, UserSlice::new(pointer, bytes_len as u64)?)?;
    let mut result = exec::ExecCloses::default();
    result
        .release
        .try_reserve_exact(count)
        .map_err(|_| Errno::ENOMEM)?;
    if actions {
        result.public_aliases = Some(Vec::new());
    }
    for offset in (0..bytes_len).step_by(8) {
        let word = raw_word(&bytes, offset)?;
        if let Some(public) = result.public_aliases.as_mut() {
            let flags = word & !u64::from(u32::MAX);
            if flags == 0 || flags & !(EXEC_FD_RELEASE | EXEC_FD_UNLOCK) != 0 {
                return Err(Errno::EINVAL);
            }
            let handle = Handle(word as u32);
            if flags & EXEC_FD_RELEASE != 0 {
                result.release.push(handle);
            }
            if flags & EXEC_FD_UNLOCK != 0 {
                public.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
                public.push(handle);
            }
        } else {
            result
                .release
                .push(Handle(u32::try_from(word).map_err(|_| Errno::EINVAL)?));
        }
    }
    result.release.sort_unstable_by_key(|handle| handle.0);
    result.release.dedup();
    if let Some(public) = result.public_aliases.as_mut() {
        public.sort_unstable_by_key(|handle| handle.0);
        public.dedup();
    }
    Ok(result)
}

#[cfg(test)]
#[path = "exec_ut.rs"]
mod tests;
