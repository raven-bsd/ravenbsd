// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Scheme IPC syscalls (`0x60..0x69`).

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

use alloc::string::String;
use alloc::sync::Arc;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};

#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::ipc::model::{self, NAME_MAX, PATH_MAX};
#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::ipc::{self, registry, router};
#[cfg(target_arch = "x86_64")]
use crate::ipc::model::{self, NAME_MAX, PATH_MAX};
#[cfg(target_arch = "x86_64")]
use crate::ipc::{self, registry, router};
use crate::process::{self, Process, handle::Object};
use crate::syscall::SyscallFrame;

/// Raw `pread(handle, buffer, len, offset)` number (PG-22; the ABI crate owns the enum value).
pub const PREAD: usize = 0x6b;
/// Raw `pwrite(handle, buffer, len, offset)` number.
pub const PWRITE: usize = 0x6c;
/// Raw `seek(handle, offset, whence) -> new_offset` number.
pub const SEEK: usize = 0x6d;
/// Raw `open_node(server_cookie, flags) -> handle` number (reviewer decision 2026-12-11).
pub const OPEN_NODE: usize = raven_abi::syscall::OPEN_NODE;
/// Raw `open_bytes(target, path, len, flags, mode) -> handle` number.
pub const OPEN_BYTES: usize = raven_abi::syscall::OPEN_BYTES;

/// Dispatch one scheme IPC syscall.
pub fn dispatch(call: raven_abi::syscall::Syscall, frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    match call {
        raven_abi::syscall::Syscall::SCHEME_REGISTER => register(&caller, frame),
        raven_abi::syscall::Syscall::OPEN => open(&caller, frame),
        raven_abi::syscall::Syscall::READ => {
            read(&caller, frame).inspect(|&bytes| account_io(&caller, false, bytes))
        }
        raven_abi::syscall::Syscall::WRITE => {
            write(&caller, frame).inspect(|&bytes| account_io(&caller, true, bytes))
        }
        raven_abi::syscall::Syscall::CLOSE => close(&caller, frame),
        raven_abi::syscall::Syscall::DUP => dup(&caller, frame),
        raven_abi::syscall::Syscall::FSTAT => fstat(&caller, frame),
        raven_abi::syscall::Syscall::SCHEME_INFO => scheme_info(&caller, frame),
        raven_abi::syscall::Syscall::CALL => call_scheme(&caller, frame),
        raven_abi::syscall::Syscall::RECV => recv(&caller, frame),
        raven_abi::syscall::Syscall::SEND => send(&caller, frame),
        _ => Err(Errno::ENOSYS),
    }
}

pub(crate) fn account_io(caller: &Process, write: bool, bytes: usize) {
    use core::sync::atomic::Ordering;

    let [read_bytes, write_bytes, read_calls, write_calls] = &caller.usage.io;
    let (total, calls) = if write {
        (write_bytes, write_calls)
    } else {
        (read_bytes, read_calls)
    };
    total.fetch_add(bytes as u64, Ordering::Relaxed);
    calls.fetch_add(1, Ordering::Relaxed);
}

fn scheme_info(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let object = caller.handles.lock().get(handle, Rights::NONE).cloned()?;
    match object {
        Object::SchemeFile(file) => Ok(file.provider as usize),
        Object::SchemeServer(server) => Ok(server.provider_id() as usize),
        _ => Err(Errno::EBADF),
    }
}

fn register(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let name = router::user_string(frame.rdi, frame.rsi, NAME_MAX)?;
    if !model::valid_scheme_name(&name) {
        return Err(Errno::EINVAL);
    }
    let handle = Handle(u32::try_from(frame.rdx).map_err(|_| Errno::EBADF)?);
    {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::ADMIN)? {
            Object::Process(process) if Arc::ptr_eq(process, caller) => {}
            _ => return Err(Errno::EACCES),
        }
    }
    registry::authorize(caller, &name)?;
    let server = registry::register(caller, &name)?;
    let rights = Rights::READ
        .union(Rights::WRITE)
        .union(Rights::DUP)
        .union(Rights::TRANSFER);
    let handle = caller
        .handles
        .lock()
        .insert(Object::SchemeServer(server), rights)?;
    Ok(handle.0 as usize)
}

fn open(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let flags = u32::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;
    let mode = u32::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    // A restricted process opens through the pinned root anchor so the broker resolves the
    // byte suffix against the chroot directory, not a stored root string.
    if crate::process::anchors::get(caller.id).root.is_some() {
        let length = usize::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
        if length == 0 || length > PATH_MAX {
            return Err(Errno::ENAMETOOLONG);
        }
        return crate::syscall::path_ctl::open_at(
            caller,
            Handle::NONE.0,
            flags,
            mode,
            u32::try_from(length).map_err(|_| Errno::EINVAL)?,
            frame.rdi,
        );
    }
    let path = router::user_string(frame.rdi, frame.rsi, PATH_MAX)?;
    let (scheme, suffix) = model::split_path(&path).map_err(|_| Errno::EINVAL)?;
    // A per-process root only affects the file namespace. Lexical `.`/`..` resolution clamps at
    // the root before the request leaves the process boundary; symlink resolution remains a
    // vfsd responsibility (K224).
    let mut root = None;
    let effective = if matches!(scheme, "file" | "vfs") {
        let caller_root = caller.root.lock().clone();
        if caller_root == "/" {
            String::from(suffix)
        } else {
            root = Some(caller_root.clone());
            process::resolve_root_path(&caller_root, suffix)
        }
    } else {
        String::from(suffix)
    };
    let server = registry::lookup(caller, scheme)?;
    let provider = registry::provider(caller, scheme)?;
    let handle = router::open(
        caller,
        server,
        provider,
        &effective,
        root.as_deref(),
        flags,
        mode,
    )?;
    Ok(handle.0 as usize)
}

/// Break copy-on-write for a scheme read response buffer before the capture copies it.
///
/// A buffer written before `fork` is a private COW page whose PTE is read-only until a write.
/// `capture::create` rejects that PTE with `EFAULT` even though the VMA is writable; a plain
/// `copy_to_user` would take the COW fault and retry. Resolve the same write fault here, once
/// per page, so the capture sees a writable private page. Bounded: the transfer limit rejects
/// oversized reads before this point.
fn fault_in_read_buffer(address: u64, len: u64) {
    const PAGE: u64 = 4096;
    const MAX_FAULT_IN: u64 = 1 << 20;
    if len == 0 || len > MAX_FAULT_IN {
        return;
    }
    let end = address.saturating_add(len);
    let mut page = address & !(PAGE - 1);
    while page < end {
        let _ =
            crate::process::handle_page_fault_access_kernel(page, raven_pager::FaultAccess::Write);
        page = page.saturating_add(PAGE);
    }
}

/// Fault in a user-to-kernel source buffer before an endpoint copy takes its state lock.
///
/// `copy_from_user` runs under the pipe/duplex state lock and its fixup reports a read fault as
/// `EFAULT` without resolving it. A pager-backed page that has never been read, such as an
/// openrsync `mmap`ed source file or a demand-paged exec image page, is absent at that point;
/// resolve each page here, in the shallow write-syscall context, so the locked copy only touches
/// present pages. Bounded: the endpoint protocol buffers are 64 KiB, and the read path uses the
/// same window.
fn fault_in_source_buffer(address: u64, len: u64) {
    crate::process::fault_in_user_read(address, len);
}

fn read(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let object = caller.handles.lock().get(handle, Rights::NONE)?.clone();
    if let Object::Pipe(end) = object {
        if !end.is_reader() {
            return Err(Errno::EBADF);
        }
        // Direction is a property of the end; the READ right still gates a revoked handle.
        caller.handles.lock().get(handle, Rights::READ)?;
        return crate::process::pipe::read(
            &end,
            raven_usercopy::UserSlice::new(frame.rsi, frame.rdx)?,
        );
    }
    if let Object::Duplex(end) = object {
        caller.handles.lock().get(handle, Rights::READ)?;
        return crate::process::duplex::read(
            &end,
            raven_usercopy::UserSlice::new(frame.rsi, frame.rdx)?,
        );
    }
    let file = ipc::file_from_handle(caller, handle, Rights::READ)?;
    crate::process::tty::check_access(caller, &file, false)?;
    fault_in_read_buffer(frame.rsi, frame.rdx);
    router::read(caller, &file, frame.rsi, frame.rdx)
}

fn write(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let object = caller.handles.lock().get(handle, Rights::NONE)?.clone();
    if let Object::Pipe(end) = object {
        if end.is_reader() {
            return Err(Errno::EBADF);
        }
        caller.handles.lock().get(handle, Rights::WRITE)?;
        fault_in_source_buffer(frame.rsi, frame.rdx);
        return crate::process::pipe::write(
            &end,
            raven_usercopy::UserSlice::new(frame.rsi, frame.rdx)?,
        );
    }
    if let Object::Duplex(end) = object {
        caller.handles.lock().get(handle, Rights::WRITE)?;
        fault_in_source_buffer(frame.rsi, frame.rdx);
        return crate::process::duplex::write(
            &end,
            raven_usercopy::UserSlice::new(frame.rsi, frame.rdx)?,
        );
    }
    let file = ipc::file_from_handle(caller, handle, Rights::WRITE)?;
    crate::process::tty::check_access(caller, &file, true)?;
    fault_in_source_buffer(frame.rsi, frame.rdx);
    router::write(caller, &file, frame.rsi, frame.rdx)
}

/// `pread(handle, buffer, len, offset) -> bytes` (PG-22).
pub fn pread(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let file = ipc::file_from_handle(&caller, handle, Rights::READ)?;
    crate::process::tty::check_access(&caller, &file, false)?;
    fault_in_read_buffer(frame.rsi, frame.rdx);
    router::pread(&caller, &file, frame.rsi, frame.rdx, frame.r10)
        .inspect(|&bytes| account_io(&caller, false, bytes))
}

/// `pwrite(handle, buffer, len, offset) -> bytes` (PG-22).
pub fn pwrite(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let file = ipc::file_from_handle(&caller, handle, Rights::WRITE)?;
    crate::process::tty::check_access(&caller, &file, true)?;
    fault_in_source_buffer(frame.rsi, frame.rdx);
    router::pwrite(&caller, &file, frame.rsi, frame.rdx, frame.r10)
        .inspect(|&bytes| account_io(&caller, true, bytes))
}

/// `seek(handle, offset: i64, whence) -> new_offset` (PG-22).
pub fn seek(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    // Any valid SchemeFile handle may move its cursor, like FSTAT (PG-23).
    let file = ipc::file_from_handle(&caller, handle, Rights::NONE)?;
    let offset = frame.rsi as i64;
    let whence = u32::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;
    let new_offset = router::seek(&caller, &file, offset, whence)?;
    usize::try_from(new_offset).map_err(|_| Errno::EOVERFLOW)
}

fn close(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    // POSIX fcntl locks are per file: closing any descriptor releases this process's locks.
    if crate::syscall::record_lock::has_locks_for(caller.id)
        && let Ok(file) = ipc::file_from_handle(caller, handle, Rights::NONE)
    {
        crate::syscall::record_lock::release_file_for(caller, &file);
    }
    router::close(caller, handle)?;
    Ok(0)
}

fn dup(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let mask = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let duplicate = router::dup(caller, handle, mask)?;
    Ok(duplicate.0 as usize)
}

fn fstat(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    // PG-23: `FSTAT` is metadata, not data access. Any valid SchemeFile handle may ask; the
    // server enforces the access its open-file description actually carries.
    let file = ipc::file_from_handle(caller, handle, Rights::NONE)?;
    router::fstat(caller, &file, frame.rsi, frame.rdx)?;
    Ok(0)
}

fn call_scheme(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    // PG-23: a typed `CALL` is a server operation selected by the OFD; the handle right does not
    // gate it. A non-SchemeFile handle is still `EBADF` in `file_from_handle`.
    let file = ipc::file_from_handle(caller, handle, Rights::NONE)?;
    router::call(caller, &file, frame.rsi, frame.rdx, frame.r10, frame.r8)
}

/// Dispatch entry for the raw `OPEN_NODE` selector.
pub fn open_node_syscall(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    open_node(&caller, frame)
}

/// `open_node(server_cookie: u64, flags: u32) -> Handle`.
///
/// A provider mints the exact client-visible OFD for a node it already opened and will attach it
/// through `SEND`. Server-only: the caller must own a live scheme registration. No OPEN, DUP or
/// request packet is sent; the kernel creates the `SchemeFile` locally with one server reference,
/// so the final `CLOSE` retires the provider's `OpenState`.
fn open_node(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let cookie = frame.rdi;
    let flags = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    if cookie == 0 || flags & !(1 | 2 | model::OPEN_EXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    if !caller.schemes.lock().iter().any(|server| server.is_live()) {
        return Err(Errno::EPERM);
    }
    let provider = caller
        .schemes
        .lock()
        .iter()
        .find(|server| server.is_live())
        .map(|server| server.provider_id())
        .ok_or(Errno::EPERM)?;
    let rights = model::open_rights(flags)
        .ok_or(Errno::EINVAL)?
        .union(Rights::TRANSFER)
        .union(Rights::DUP);
    let file = raven_kmem::Shared::try_new(crate::ipc::SchemeFile {
        close_slot: Some(router::reserve_close(caller)?),
        id: crate::ipc::next_file_id(),
        provider,
        server: Arc::clone(caller),
        server_cookie: AtomicU64::new(cookie),
        server_refs: AtomicU32::new(0),
        has_flock: AtomicBool::new(false),
        node_type: AtomicU32::new(0),
        exec_origin: spin::Mutex::new(None),
        execute_only: flags == model::OPEN_EXEC,
    })
    .map_err(|_| Errno::ENOMEM)?;
    let mut handles = caller.handles.lock();
    let handle = handles.insert(Object::SchemeFile(file.clone()), rights)?;
    file.server_refs
        .store(1, core::sync::atomic::Ordering::Release);
    Ok(handle.0 as usize)
}

/// `open_bytes(target, path, len, flags, mode) -> Handle`.
///
/// Open one captured byte path on the provider behind `target`'s server. Used by the broker for
/// names that cannot be represented as UTF-8; the provider's `open_bytes` sees the exact bytes.
pub fn open_bytes_syscall(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let target = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let file = crate::ipc::file_from_handle(&caller, target, Rights::NONE)?;
    if file.execute_only {
        return Err(Errno::EBADF);
    }
    let length = usize::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;
    if length == 0 || length > 4095 {
        return Err(Errno::EINVAL);
    }
    let flags = u32::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    let mode = u32::try_from(frame.r8).map_err(|_| Errno::EINVAL)?;
    let handle = router::open_bytes(
        &caller,
        Arc::clone(&file.server),
        file.provider,
        frame.rsi,
        u64::try_from(length).map_err(|_| Errno::EINVAL)?,
        flags,
        mode,
        0,
        0,
    )?;
    Ok(handle.0 as usize)
}

fn recv(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = router::recv(caller, frame.rdi, frame.rsi)?;
    Ok(handle.0 as usize)
}

fn send(caller: &Arc<Process>, frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    router::send(caller, handle, frame.rsi, frame.rdx)?;
    Ok(0)
}
