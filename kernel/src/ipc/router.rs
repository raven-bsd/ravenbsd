// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Packet routing between scheme clients and servers.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use super::retirement::{Queue, Slot};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use raven_kmem::{Shared, SharedReservation, WeakShared};
use raven_pager::index::SparseIndex;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_pager::PagerPacket;
use raven_pager::managed::{MANAGED_SIZE, ManagedPacket};
use raven_usercopy::UserSlice;
use spin::Mutex;

use crate::process::handle::{MemObject, Object};
use crate::process::{self, Process};
use crate::sched;
use crate::usercopy::copy_to_user;

use super::capture::{self, Direction};
use super::model;
use super::protocol::{
    self, InternalReply, MAX_TRANSFER, OFFSET_EXPLICIT, Opcode, PACKET_SIZE, REPLY_HANDLE,
    SchemePacket, attachment_rights,
};
use super::{KernelGrant, PendingRequest, RequestBuffers, SchemeFile};
use super::{next_file_id, next_request_id, registry};

/// One-shot delegated creation contexts, keyed by the submitting thread id.
///
/// A broker records the context of the request it is serving with `PROC_DELEGATE`; the next
/// request that thread submits consumes it. Keeping this out of the process or thread struct
/// leaves the scheduler and process model untouched; the slot is bounded by the thread count and
/// a stale entry can only lower the credentials of a later request, never raise them.
static DELEGATIONS: Mutex<Vec<(u32, super::CreationStamp)>> = Mutex::new(Vec::new());

/// Record `stamp` as the next request context for the calling thread.
pub fn set_delegation(stamp: super::CreationStamp) -> Result<(), Errno> {
    let tid = sched::current_thread().map_or(0, |thread| thread.tid);
    if tid == 0 {
        return Err(Errno::ESRCH);
    }
    let mut slots = DELEGATIONS.lock();
    slots.retain(|(slot, _)| *slot != tid);
    slots.push((tid, stamp));
    Ok(())
}

/// Take the delegated context queued for `tid`, if any.
pub fn take_delegation(tid: u32) -> Option<super::CreationStamp> {
    if tid == 0 {
        return None;
    }
    let mut slots = DELEGATIONS.lock();
    let index = slots.iter().position(|(slot, _)| *slot == tid)?;
    Some(slots.swap_remove(index).1)
}

/// Maximum outstanding client requests one process may hold.
const MAX_CLIENT_REQUESTS: usize = 1024;

/// K147 router stage-trace counters (first 64 invocations each).
static K147_RT: AtomicU64 = AtomicU64::new(0);
static K147_DELIVER: AtomicU64 = AtomicU64::new(0);
static K147_SEND: AtomicU64 = AtomicU64::new(0);

/// The current thread's trace id, or zero when there is no thread context.
///
/// The disabled (untraced) path is this one branch-free read: an id of zero is stamped unchanged,
/// so a request that is not part of a trace pays no allocation and no extra work.
fn current_trace_id() -> u64 {
    crate::sched::current_thread().map_or(0, |thread| thread.trace_id.load(Ordering::Acquire))
}

/// S918 deferred-close trace, enabled by `s918-closecheck` on the kernel command line.
///
/// The first call parses the command line once; every later check is a cached atomic load, so a
/// boot without the flag pays one relaxed load per `RECV` iteration.
fn s918_trace() -> bool {
    static STATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s918-closecheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// S933 deferred-close storage trace, enabled by `s933-closecheck` on the kernel command line.
///
/// Like [`s918_trace`] the first call parses the command line once and every later check is a
/// cached atomic load, so a boot without the flag pays one relaxed load per `RECV` iteration.
fn s933_trace() -> bool {
    static STATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s933-closecheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// K66 wire open-flag bits (`raven-proto-fs::WIRE_OPEN_*`). The kernel carries the set and
/// rejects unknown bits; combination checks are the server's typed `OpenFlags` job.
const WIRE_OPEN_MASK: u32 = raven_proto_fs::WIRE_OPEN_MASK as u32;
/// Read access bit.
const WIRE_OPEN_READ: u32 = 1;
/// Write access bit.
const WIRE_OPEN_WRITE: u32 = 2;
/// Access-mode mask.
const WIRE_OPEN_ACCESS: u32 = WIRE_OPEN_READ | WIRE_OPEN_WRITE | model::OPEN_EXEC;

/// One deferred last-close notification: one `CLOSE` per server reference, delivered when the
/// owning server drains its own queue from a shallow server context.
///
/// The client is weak: the notice is the kernel's last word to the server and must outlive the
/// client process, but it must not keep that process (and its address space) referenced past the
/// client's lifetime. A client that has been released falls back to the receiving server as the
/// notification's accounting context, the same fallback `defer_close` already used when no
/// process context exists.
struct CloseNotice {
    client: Option<Weak<Process>>,
    id: u64,
    cookie: u64,
    count: u32,
}

/// Deferred last-close notifications owned by one server, in creation order.
struct ServerCloseNotices {
    server: Arc<Process>,
    notices: Queue<CloseNotice>,
}

/// Last-close notifications produced by `SchemeFile::drop`, keyed by the owning server id.
///
/// A drop can run inside the deep server `SEND` path (when an in-flight request was the last
/// holder), so the notice is queued instead of building requests there. Each server owns one
/// FIFO entry: `recv` looks it up by id and services only that entry, so another server's
/// backlog is never scanned, and an unrelated server's latency is not coupled to it. The entry
/// keeps the owning `Arc<Process>` so a notice outlives the client but never the server.
static CLOSE_NOTICES: Mutex<SparseIndex<u64, ServerCloseNotices>> = Mutex::new(SparseIndex::new());

enum PagerWork {
    Release(ManagedPacket),
    Writeback(WeakShared<MemObject>),
}

/// Deferred managed work owned by one provider, in creation order.
///
/// A pager object drops its last client handle or mapping in unmap/close/process-teardown
/// context, including a retiring thread. The release is queued here and delivered to the
/// provider by its next `RECV`, so the drop never builds a request or waits for the provider.
static PAGER_WORK: Mutex<SparseIndex<u64, Queue<PagerWork>>> = Mutex::new(SparseIndex::new());

/// Close requests one `RECV` may add to its own server queue.
///
/// The server processes one request per `RECV`, so a larger batch would only grow the queue and
/// its kernel memory; the rest of a notice stays queued in order and is delivered by later
/// receives. The bound applies to every server independently.
const MAX_CLOSE_QUEUE: usize = 16;

/// Open a path on `server` and return a new scheme-file handle.
pub fn open(
    caller: &Arc<Process>,
    server: Arc<Process>,
    provider: u64,
    path: &str,
    root: Option<&str>,
    flags: u32,
    mode: u32,
) -> Result<Handle, Errno> {
    if flags & !WIRE_OPEN_MASK != 0 || flags & model::OPEN_EXEC != 0 && flags != model::OPEN_EXEC {
        return Err(Errno::EINVAL);
    }
    // Rights follow only the access bits; O_TRUNC/O_APPEND/O_EXCL/O_DIRECTORY/O_NOFOLLOW travel
    // through the wire flags and are validated by the server's `OpenFlags`. A SchemeFile is a
    // transferable capability (C14), so retain TRANSFER for attachments and cross-process
    // references.
    let rights = model::open_rights(flags & WIRE_OPEN_ACCESS)
        .ok_or(Errno::EINVAL)?
        .union(Rights::TRANSFER);
    let file = Shared::try_new(SchemeFile {
        close_slot: Some(reserve_close(&server)?),
        id: next_file_id(),
        provider,
        server: Arc::clone(&server),
        server_cookie: AtomicU64::new(0),
        server_refs: AtomicU32::new(0),
        has_flock: AtomicBool::new(false),
        node_type: AtomicU32::new(0),
        exec_origin: Mutex::new(None),
        execute_only: flags == model::OPEN_EXEC,
    })
    .map_err(|_| Errno::ENOMEM)?;
    let handle = caller
        .handles
        .lock()
        .insert(Object::SchemeFile(file.clone()), rights)?;
    let mut packet = SchemePacket::request(Opcode::Open, next_request_id(), file.id);
    packet.trace_id = current_trace_id();
    packet.flags = flags as u16;
    // The creation mode is the caller's: an explicit `0000` must reach the server as zero and
    // stays zero through the caller's mask. A caller that omits the mode applies its own default
    // before the syscall (libc and the scheme client both supply one); the kernel never invents
    // one here, so the request stamp carries the exact requested mode.
    packet.mode = mode & raven_abi::types::umask::ALLPERMS;
    if packet.set_path(path.as_bytes()).is_err() {
        // The server never saw an OPEN, so no CLOSE is owed.
        file.server_refs.store(0, Ordering::Release);
        let _ = crate::event::close_handle(caller, handle);
        return Err(Errno::ENAMETOOLONG);
    }
    if let Some(root) = root {
        if !path.starts_with(root) {
            file.server_refs.store(0, Ordering::Release);
            let _ = crate::event::close_handle(caller, handle);
            return Err(Errno::ENOENT);
        }
        packet.root_len = u32::try_from(root.len()).map_err(|_| Errno::ENAMETOOLONG)?;
    }
    let request = PendingRequest::new(
        Arc::clone(caller),
        server,
        Some(file.clone()),
        Opcode::Open,
        packet,
        RequestBuffers::default(),
    )
    .inspect_err(|_| {
        file.server_refs.store(0, Ordering::Release);
        let _ = crate::event::close_handle(caller, handle);
    })?;
    let result = submit(&request).and_then(|_| {
        file.server_refs.store(1, Ordering::Release);
        wait(caller, &request)
    });
    match result {
        Ok((0, _)) => {
            let response = request.response()?;
            if response.flags & REPLY_HANDLE != 0 && response.attach_count == 1 {
                let attached = response.attach[0].handle;
                let attached = Handle(attached);
                // The attachment replaces this provisional SchemeFile; it owns no server state.
                file.server_refs.store(0, Ordering::Release);
                let _ = crate::event::close_handle(caller, handle);
                return Ok(attached);
            }
            file.server_cookie
                .store(response.server_cookie, Ordering::Release);
            Ok(handle)
        }
        Ok((status, _)) => {
            // The server rejected the OPEN; it created no description to close.
            file.server_refs.store(0, Ordering::Release);
            let _ = crate::event::close_handle(caller, handle);
            Err(status_errno(status))
        }
        Err(error) => {
            // The OPEN may have reached the server before the wait failed; send one CLOSE so a
            // description the client cannot see is not leaked. An unknown id is harmless.
            let _ = crate::event::close_handle(caller, handle);
            Err(error)
        }
    }
}

/// Open a byte path delivered as a captured request buffer.
///
/// The kernel validates the bytes and captures them into the server exactly like a `READ`
/// buffer; `Opcode::Open` with a nonzero `buffer_len` tells the server to read the path from the
/// capture instead of the 256-byte inline field. This is the R05 byte-path transport; the
/// directory-relative walk is still staged.
#[allow(clippy::too_many_arguments)] // The captured byte path needs its own address/length pair.
pub fn open_bytes(
    caller: &Arc<Process>,
    server: Arc<Process>,
    provider: u64,
    path_address: u64,
    path_len: u64,
    flags: u32,
    mode: u32,
    base_proxy: u64,
    root_proxy: u64,
) -> Result<Handle, Errno> {
    if flags & !WIRE_OPEN_MASK != 0 || flags & model::OPEN_EXEC != 0 && flags != model::OPEN_EXEC {
        return Err(Errno::EINVAL);
    }
    if path_len == 0 || path_len > MAX_TRANSFER {
        return Err(Errno::EINVAL);
    }
    let rights = model::open_rights(flags & WIRE_OPEN_ACCESS)
        .ok_or(Errno::EINVAL)?
        .union(Rights::TRANSFER);
    let file = Shared::try_new(SchemeFile {
        close_slot: Some(reserve_close(&server)?),
        id: next_file_id(),
        provider,
        server: Arc::clone(&server),
        server_cookie: AtomicU64::new(0),
        server_refs: AtomicU32::new(0),
        has_flock: AtomicBool::new(false),
        node_type: AtomicU32::new(0),
        exec_origin: Mutex::new(None),
        execute_only: flags == model::OPEN_EXEC,
    })
    .map_err(|_| Errno::ENOMEM)?;
    let handle = caller
        .handles
        .lock()
        .insert(Object::SchemeFile(file.clone()), rights)?;
    let capture = match capture::create(caller, &server, path_address, path_len, Direction::Input) {
        Ok(capture) => capture,
        Err(error) => {
            file.server_refs.store(0, Ordering::Release);
            let _ = crate::event::close_handle(caller, handle);
            return Err(error);
        }
    };
    let mut packet = SchemePacket::request(Opcode::Open, next_request_id(), file.id);
    packet.trace_id = current_trace_id();
    packet.flags = flags as u16;
    packet.mode = mode & raven_abi::types::umask::ALLPERMS;
    packet.buffer_len = path_len;
    // The broker's proxy id for a relative `OPEN_AT`; zero means absolute/cwd-less.
    packet.offset = base_proxy;
    // The pinned root anchor for a restricted process; zero means unrooted.
    packet.root_proxy = root_proxy;
    let request = PendingRequest::new(
        Arc::clone(caller),
        server,
        Some(file.clone()),
        Opcode::Open,
        packet,
        RequestBuffers {
            buffer: Some(capture),
            response: None,
            kernel_data: None,
        },
    )
    .inspect_err(|_| {
        file.server_refs.store(0, Ordering::Release);
        let _ = crate::event::close_handle(caller, handle);
    })?;
    let result = submit(&request).and_then(|_| {
        file.server_refs.store(1, Ordering::Release);
        wait(caller, &request)
    });
    match result {
        Ok((0, _)) => {
            let response = request.response()?;
            if response.flags & REPLY_HANDLE != 0 && response.attach_count == 1 {
                let attached = Handle(response.attach[0].handle);
                file.server_refs.store(0, Ordering::Release);
                let _ = crate::event::close_handle(caller, handle);
                return Ok(attached);
            }
            file.server_cookie
                .store(response.server_cookie, Ordering::Release);
            Ok(handle)
        }
        Ok((status, _)) => {
            file.server_refs.store(0, Ordering::Release);
            let _ = crate::event::close_handle(caller, handle);
            Err(status_errno(status))
        }
        Err(error) => {
            let _ = crate::event::close_handle(caller, handle);
            Err(error)
        }
    }
}

/// Read from a scheme file at the open-file-description cursor.
pub fn read(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    address: u64,
    len: u64,
) -> Result<usize, Errno> {
    read_at(caller, file, address, len, None)
}

/// Positional read; the server cursor must not move (PG-22).
pub fn pread(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    address: u64,
    len: u64,
    offset: u64,
) -> Result<usize, Errno> {
    read_at(caller, file, address, len, Some(offset))
}

/// Positional read into kernel-owned output frames for the internal exec path.
///
/// The caller's address space is never mapped or written. The returned buffer is exactly the
/// validated result prefix; a provider error delivers no bytes.
pub fn pread_kernel(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    offset: u64,
    len: u64,
) -> Result<Vec<u8>, Errno> {
    if len == 0 || offset.checked_add(len).is_none() {
        return Err(if len == 0 {
            Errno::EINVAL
        } else {
            Errno::EOVERFLOW
        });
    }
    ensure_server(&file.server)?;
    let length = usize::try_from(len).map_err(|_| Errno::E2BIG)?;
    if len > MAX_TRANSFER {
        return Err(Errno::E2BIG);
    }
    // Reserve in the client before submitting. The provider's SEND path only copies into
    // the prepared buffer, avoiding allocator growth under the IPC completion stack.
    let mut output = Vec::new();
    output
        .try_reserve_exact(length)
        .map_err(|_| Errno::ENOMEM)?;
    output.resize(length, 0);
    let capture = capture::create_kernel(caller, &file.server, len)?;
    let mut packet = SchemePacket::request(Opcode::Read, next_request_id(), file.server_id());
    packet.trace_id = current_trace_id();
    packet.buffer_len = len;
    packet.offset = offset;
    packet.flags = OFFSET_EXPLICIT;
    packet.server_cookie = file.server_cookie.load(Ordering::Acquire);
    let request = PendingRequest::new_internal(
        caller,
        file,
        packet,
        RequestBuffers {
            buffer: Some(capture),
            response: None,
            kernel_data: Some(output),
        },
        InternalReply::Pread { capacity: len },
    )?;
    let (status, result) = submit_kernel_request(caller, &request)?;
    if status != 0 {
        return Err(status_errno(status));
    }
    let data = request
        .buffers
        .lock()
        .kernel_data
        .take()
        .ok_or(Errno::ENOMEM)?;
    if data.len() as u64 != result {
        return Err(Errno::EPROTO);
    }
    crate::syscall::ipc::account_io(caller, false, data.len());
    Ok(data)
}

/// Ask a held file's provider for one exact private managed-file grant.
///
/// The attachment is collected into kernel storage rather than installed in the caller's handle
/// table. The caller receives the grant and the validated protection ceiling.
pub fn map_file_kernel(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    offset: u64,
    len: u64,
    protection: u32,
) -> Result<KernelGrant, Errno> {
    ensure_server(&file.server)?;
    let map = raven_proto_fs::FileMapRequest::new(offset, len, false, protection);
    let mut encoded = [0u8; raven_proto_fs::FILE_MAP_LEN];
    map.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
    let mut scheme = SchemePacket::request(Opcode::Call, next_request_id(), file.server_id());
    scheme.trace_id = current_trace_id();
    scheme.server_cookie = file.server_cookie.load(Ordering::Acquire);
    scheme.data_len = raven_proto_fs::FILE_MAP_LEN as u32;
    scheme
        .data
        .get_mut(..raven_proto_fs::FILE_MAP_LEN)
        .ok_or(Errno::EINVAL)?
        .copy_from_slice(&encoded);
    // The reply carries only an attachment pair; no user response capture exists.
    scheme.response_len = 0;
    let request = PendingRequest::new_internal(
        caller,
        file,
        scheme,
        RequestBuffers::default(),
        InternalReply::FileMap {
            offset,
            len,
            protection,
        },
    )?;
    let (status, _) = submit_kernel_request(caller, &request)?;
    if status != 0 {
        return Err(status_errno(status));
    }
    let (grant, ceiling) = request.take_kernel_grant()?;
    grant.retain_origin(file);
    Ok((grant, ceiling))
}

fn read_at(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    address: u64,
    len: u64,
    positional: Option<u64>,
) -> Result<usize, Errno> {
    if len == 0 {
        return Ok(0);
    }
    if let Some(offset) = positional
        && offset.checked_add(len).is_none()
    {
        return Err(Errno::EOVERFLOW);
    }
    let trace = super::trace_k147() && K147_RT.fetch_add(1, Ordering::Relaxed) < 64;
    let trace_start = if trace { crate::time::now_ns() } else { 0 };
    ensure_server(&file.server)?;
    let capture = capture::create(caller, &file.server, address, len, Direction::Output)?;
    let trace_capture = if trace { crate::time::now_ns() } else { 0 };
    let mut packet = SchemePacket::request(Opcode::Read, next_request_id(), file.server_id());
    packet.trace_id = current_trace_id();
    packet.buffer_len = len;
    packet.offset = positional.unwrap_or(0);
    packet.flags = if positional.is_some() {
        OFFSET_EXPLICIT
    } else {
        0
    };
    packet.server_cookie = file.server_cookie.load(Ordering::Acquire);
    let request = PendingRequest::new(
        Arc::clone(caller),
        Arc::clone(&file.server),
        Some(file.clone()),
        Opcode::Read,
        packet,
        RequestBuffers {
            buffer: Some(capture),
            response: None,
            kernel_data: None,
        },
    )?;
    let trace_new = if trace { crate::time::now_ns() } else { 0 };
    submit(&request)?;
    let trace_submit = if trace { crate::time::now_ns() } else { 0 };
    let (status, result) = wait(caller, &request)?;
    let trace_wait = if trace { crate::time::now_ns() } else { 0 };
    if trace {
        crate::kprintln!(
            "k147 rt op=read len={} capture={} new={} submit={} wait={} total={}",
            len,
            trace_capture.saturating_sub(trace_start),
            trace_new.saturating_sub(trace_capture),
            trace_submit.saturating_sub(trace_new),
            trace_wait.saturating_sub(trace_submit),
            trace_wait.saturating_sub(trace_start)
        );
    }
    if status != 0 {
        return Err(status_errno(status));
    }
    Ok(usize::try_from(result).unwrap_or(usize::MAX))
}

/// Write to a scheme file at the open-file-description cursor.
pub fn write(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    address: u64,
    len: u64,
) -> Result<usize, Errno> {
    write_at(caller, file, address, len, None)
}

/// Positional write; the server cursor must not move (PG-22).
pub fn pwrite(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    address: u64,
    len: u64,
    offset: u64,
) -> Result<usize, Errno> {
    write_at(caller, file, address, len, Some(offset))
}

fn write_at(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    address: u64,
    len: u64,
    positional: Option<u64>,
) -> Result<usize, Errno> {
    if len == 0 {
        return Ok(0);
    }
    if let Some(offset) = positional
        && offset.checked_add(len).is_none()
    {
        return Err(Errno::EOVERFLOW);
    }
    ensure_server(&file.server)?;
    let capture = capture::create(caller, &file.server, address, len, Direction::Input)?;
    let mut packet = SchemePacket::request(Opcode::Write, next_request_id(), file.server_id());
    packet.trace_id = current_trace_id();
    packet.buffer_len = len;
    packet.offset = positional.unwrap_or(0);
    packet.flags = if positional.is_some() {
        OFFSET_EXPLICIT
    } else {
        0
    };
    packet.server_cookie = file.server_cookie.load(Ordering::Acquire);
    let request = PendingRequest::new(
        Arc::clone(caller),
        Arc::clone(&file.server),
        Some(file.clone()),
        Opcode::Write,
        packet,
        RequestBuffers {
            buffer: Some(capture),
            response: None,
            kernel_data: None,
        },
    )?;
    let (status, result) = submit(&request).and_then(|_| wait(caller, &request))?;
    if status != 0 {
        return Err(status_errno(status));
    }
    Ok(usize::try_from(result).unwrap_or(usize::MAX))
}

/// Move the server-side file cursor and return the new offset (PG-22).
pub fn seek(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    offset: i64,
    whence: u32,
) -> Result<u64, Errno> {
    ensure_server(&file.server)?;
    let mut packet = SchemePacket::request(Opcode::Seek, next_request_id(), file.server_id());
    packet.trace_id = current_trace_id();
    packet.offset = offset as u64;
    packet.flags = u16::try_from(whence).map_err(|_| Errno::EINVAL)?;
    packet.server_cookie = file.server_cookie.load(Ordering::Acquire);
    let request = PendingRequest::new(
        Arc::clone(caller),
        Arc::clone(&file.server),
        Some(file.clone()),
        Opcode::Seek,
        packet,
        RequestBuffers::default(),
    )?;
    let (status, _) = submit(&request).and_then(|_| wait(caller, &request))?;
    if status != 0 {
        return Err(status_errno(status));
    }
    Ok(request.response()?.offset)
}

/// Close a scheme file (the local handle is always closed; the server sees the CLOSE only when
/// the last kernel reference goes away).
pub fn close(caller: &Arc<Process>, handle: Handle) -> Result<(), Errno> {
    let file = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::NONE)? {
            Object::SchemeFile(file) => Some(file.clone()),
            // In-kernel endpoints have no userspace server to notify. `close_handle` drops the
            // last Arc; the endpoint's Drop then wakes its peer and releases the side lifetime.
            Object::Pipe(_) | Object::Duplex(_) => None,
            _ => return Err(Errno::EBADF),
        }
    };
    crate::event::close_handle(caller, handle)?;
    if let Some(file) = file {
        close_file(file);
    }
    Ok(())
}

/// Explicit close and final unmap run outside handle and VM locks. Publish
/// the last OFD close before the caller can submit a subsequent request.
/// A deep drop (exit, failed delivery) still uses SchemeFile's deferred path.
pub(crate) fn close_file(file: Shared<SchemeFile>) {
    if let Some(file) = Shared::into_inner(file) {
        // No other handle, transfer or in-flight request references this open-file description.
        // Build the CLOSE requests here, in the shallow close-syscall context, so they are
        // queued before the caller's next request.
        let references = file.server_refs.swap(0, Ordering::AcqRel);
        if references > 0 {
            let sent = close_notify(
                &file.server,
                file.server_id(),
                file.server_cookie.load(Ordering::Acquire),
                references,
            );
            // Drop owns the reserved FIFO link even if shallow submission
            // ran out of request or queue storage after a partial batch.
            file.server_refs
                .store(references.saturating_sub(sent), Ordering::Release);
        }
    }
}

/// Duplicate a scheme-file handle.
pub fn dup(caller: &Arc<Process>, handle: Handle, mask: u32) -> Result<Handle, Errno> {
    let file = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::NONE)? {
            Object::SchemeFile(file) => file.clone(),
            _ => return Err(Errno::EBADF),
        }
    };
    let duplicate = caller.handles.lock().dup(handle, Rights(mask))?;
    let mut packet = SchemePacket::request(Opcode::Dup, next_request_id(), file.server_id());
    packet.trace_id = current_trace_id();
    packet.server_cookie = file.server_cookie.load(Ordering::Acquire);
    let request = PendingRequest::new(
        Arc::clone(caller),
        Arc::clone(&file.server),
        Some(file.clone()),
        Opcode::Dup,
        packet,
        RequestBuffers::default(),
    )
    .inspect_err(|_| {
        let _ = crate::event::close_handle(caller, duplicate);
    })?;
    // One server reference per duplicate. The notification must be enqueued; a failed submit
    // rolls the duplicate back instead of leaving the server's count short.
    file.server_refs.fetch_add(1, Ordering::AcqRel);
    if let Err(error) = submit(&request) {
        file.server_refs.fetch_sub(1, Ordering::AcqRel);
        let _ = crate::event::close_handle(caller, duplicate);
        return Err(error);
    }
    Ok(duplicate)
}

/// Stat a scheme file; the server returns inline bytes in the response packet.
pub fn fstat(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    address: u64,
    len: u64,
) -> Result<(), Errno> {
    let response = if len > 0 {
        Some(capture::create(
            caller,
            &file.server,
            address,
            len,
            Direction::Output,
        )?)
    } else {
        None
    };
    let mut packet = SchemePacket::request(Opcode::Fstat, next_request_id(), file.server_id());
    packet.trace_id = current_trace_id();
    packet.server_cookie = file.server_cookie.load(Ordering::Acquire);
    packet.response_len = len;
    let request = PendingRequest::new(
        Arc::clone(caller),
        Arc::clone(&file.server),
        Some(file.clone()),
        Opcode::Fstat,
        packet,
        RequestBuffers {
            buffer: None,
            response,
            kernel_data: None,
        },
    )?;
    let (status, _) = submit(&request).and_then(|_| wait(caller, &request))?;
    if status != 0 {
        return Err(status_errno(status));
    }
    Ok(())
}

/// Stat a scheme file into a kernel buffer without a client capture.
///
/// This is the internal exec path. The server returns its 64-byte record inline; the client
/// response buffer is zero-length and the internal contract requires the full inline record.
pub fn fstat_kernel(caller: &Arc<Process>, file: &Shared<SchemeFile>) -> Result<[u8; 64], Errno> {
    ensure_server(&file.server)?;
    let mut packet = SchemePacket::request(Opcode::Fstat, next_request_id(), file.server_id());
    packet.trace_id = current_trace_id();
    packet.server_cookie = file.server_cookie.load(Ordering::Acquire);
    packet.response_len = 0;
    let request = PendingRequest::new_internal(
        caller,
        file,
        packet,
        RequestBuffers::default(),
        InternalReply::Fstat,
    )?;
    let (status, _) = submit_kernel_request(caller, &request)?;
    if status != 0 {
        return Err(status_errno(status));
    }
    let response = request.response()?;
    Ok(response.data)
}

/// Typed call with an optional response buffer.
pub fn call(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    request_address: u64,
    request_len: u64,
    response_address: u64,
    response_len: u64,
) -> Result<usize, Errno> {
    // A path CALL from a restricted process carries its pinned root proxy; the broker uses it
    // to confine the provider final operation. OFD-scoped calls ignore it.
    let root_proxy = {
        let state = crate::process::anchors::get(caller.id);
        match state.root {
            Some(root) => match caller.handles.lock().get(root, Rights::NONE) {
                Ok(Object::SchemeFile(file)) => file.server_id(),
                _ => 0,
            },
            None => 0,
        }
    };
    typed_call(
        caller,
        file,
        Opcode::Call,
        request_address,
        request_len,
        response_address,
        response_len,
        None,
        None,
        root_proxy,
    )
}

/// Submit one `CALL` whose request bytes are built in the kernel.
///
/// The request travels in the scheme packet's inline data (bounded by `MAX_DATA`), so the caller
/// does not have to reserve or clobber a user buffer for it. The response is still captured from
/// the caller's user range. The kernel `GET_CWD` uses this to ask the broker for the cwd path.
pub fn call_inline(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    data: &[u8],
    response_address: u64,
    response_len: u64,
    root_proxy: u64,
) -> Result<usize, Errno> {
    typed_call(
        caller,
        file,
        Opcode::Call,
        0,
        0,
        response_address,
        response_len,
        None,
        Some(data),
        root_proxy,
    )
}

/// Submit one provider-facing `FsNode` request with the live parent's caller stamp.
///
/// The caller must have already validated that `parent` is a live, writable request it serves;
/// this function only builds the child admission. The stamp is copied directly, so no
/// thread-local delegation state is involved and a failed admission cannot affect a later request.
pub fn fsnode(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    parent: (&Shared<PendingRequest>, u64),
    request_address: u64,
    request_len: u64,
    response_address: u64,
    response_len: u64,
) -> Result<usize, Errno> {
    typed_call(
        caller,
        file,
        Opcode::FsNode,
        request_address,
        request_len,
        response_address,
        response_len,
        Some(parent),
        None,
        0,
    )
}

/// Submit one ordinary `CALL` under the live parent's caller stamp.
///
/// This is the VF-10 broker hop for metadata calls such as `Fchown`/`Futimens`: the child packet
/// carries the authenticated parent stamp, and the caller has already validated the exact
/// provider binding.
pub fn forward_call(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    parent: (&Shared<PendingRequest>, u64),
    request_address: u64,
    request_len: u64,
    response_address: u64,
    response_len: u64,
) -> Result<usize, Errno> {
    typed_call(
        caller,
        file,
        Opcode::Call,
        request_address,
        request_len,
        response_address,
        response_len,
        Some(parent),
        None,
        0,
    )
}

#[allow(clippy::too_many_arguments)] // The typed CALL carries two request and two response fields.
fn typed_call(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    opcode: Opcode,
    request_address: u64,
    request_len: u64,
    response_address: u64,
    response_len: u64,
    parent: Option<(&Shared<PendingRequest>, u64)>,
    inline_request: Option<&[u8]>,
    root_proxy: u64,
) -> Result<usize, Errno> {
    if file.execute_only {
        return Err(Errno::EBADF);
    }
    let trace = super::trace_k147() && K147_RT.fetch_add(1, Ordering::Relaxed) < 64;
    let trace_start = if trace { crate::time::now_ns() } else { 0 };
    ensure_server(&file.server)?;
    let request_capture = if inline_request.is_none() && request_len > 0 {
        Some(capture::create(
            caller,
            &file.server,
            request_address,
            request_len,
            Direction::Input,
        )?)
    } else {
        None
    };
    let response_capture = if response_len > 0 {
        Some(capture::create(
            caller,
            &file.server,
            response_address,
            response_len,
            Direction::Output,
        )?)
    } else {
        None
    };
    let trace_capture = if trace { crate::time::now_ns() } else { 0 };
    let mut packet = SchemePacket::request(opcode, next_request_id(), file.server_id());
    packet.trace_id = current_trace_id();
    packet.root_proxy = root_proxy;
    packet.buffer_len = if inline_request.is_some() {
        0
    } else {
        request_len
    };
    packet.response_len = response_len;
    if let Some(data) = inline_request {
        if data.len() > protocol::MAX_DATA {
            return Err(Errno::E2BIG);
        }
        packet
            .data
            .get_mut(..data.len())
            .ok_or(Errno::E2BIG)?
            .copy_from_slice(data);
        packet.data_len = u32::try_from(data.len()).map_err(|_| Errno::E2BIG)?;
    }
    packet.server_cookie = file.server_cookie.load(Ordering::Acquire);
    let request_slot = request_capture.as_ref().and_then(|item| item.slot_index());
    let reply_slot = response_capture.as_ref().and_then(|item| item.slot_index());
    let request_addr = request_capture.as_ref().map(|item| item.address());
    let reply_addr = response_capture.as_ref().map(|item| item.address());
    let near_full = capture::trace_s125()
        && capture::slot_stats().active.saturating_add(2)
            >= crate::memory::uspace::capture_window::SLOTS;
    if near_full {
        let stats = capture::slot_stats();
        crate::kprintln!(
            "s125: call pair id={} req_slot={:?} reply_slot={:?} req_addr={:?} reply_addr={:?} active={} peak={}",
            packet.request_id,
            request_slot,
            reply_slot,
            request_addr,
            reply_addr,
            stats.active,
            stats.peak
        );
    }
    let request = PendingRequest::new_with_stamp(
        Arc::clone(caller),
        Arc::clone(&file.server),
        Some(file.clone()),
        opcode,
        packet,
        RequestBuffers {
            buffer: request_capture,
            response: response_capture,
            kernel_data: None,
        },
        parent.map(|(request, _)| request.stamp),
    )?;
    let trace_new = if trace { crate::time::now_ns() } else { 0 };
    submit(&request)?;
    let trace_submit = if trace { crate::time::now_ns() } else { 0 };
    let (status, result) = wait(caller, &request)?;
    let trace_wait = if trace { crate::time::now_ns() } else { 0 };
    if trace {
        crate::kprintln!(
            "k147 rt op=call req={} resp={} capture={} new={} submit={} wait={} total={}",
            request_len,
            response_len,
            trace_capture.saturating_sub(trace_start),
            trace_new.saturating_sub(trace_capture),
            trace_submit.saturating_sub(trace_new),
            trace_wait.saturating_sub(trace_submit),
            trace_wait.saturating_sub(trace_start)
        );
    }
    if near_full {
        let stats = capture::slot_stats();
        crate::kprintln!(
            "s125: call done id={} status={} result={} active={} peak={} acquires={} releases={}",
            request.id,
            status,
            result,
            stats.active,
            stats.peak,
            stats.acquires,
            stats.releases
        );
    }
    if status != 0 {
        return Err(status_errno(status));
    }
    if opcode == Opcode::FsNode
        && let Some((parent, mount)) = parent
    {
        let response = request.response()?;
        // Use the handle installed by SEND, never one read back from a
        // writable broker buffer.
        *parent.fsnode_attach.lock() =
            (response.attach_count == 1).then(|| (mount, Handle(response.attach[0].handle)));
    }
    Ok(usize::try_from(result).unwrap_or(usize::MAX))
}

/// Send one kernel pager PageIn/PageOut request to the object's pager and wait for the reply.
///
/// The pager identifies the object by the handle value it received from `MEMOBJ_CREATE`. The
/// request carries a bounded `PagerPacket` in the existing scheme `CALL` inline data; the pager
/// supplies through `PAGER_SUPPLY` and replies with `SEND`.
#[cfg_attr(
    target_arch = "aarch64",
    allow(dead_code) // the pager service is compiled for x86-64 only
)]
pub fn pager_call(
    client: &Arc<Process>,
    object: &Shared<MemObject>,
    page: u64,
    kind: u16,
) -> Result<i32, Errno> {
    let server = object.pager_process().ok_or(Errno::EIO)?;
    let key = object.pager_handle();
    pager_call_key(client, server, key, page, kind)
}

/// Send one pager request by provider/key without holding the `MemObject` across the wait.
pub fn pager_call_key(
    client: &Arc<Process>,
    server: Arc<Process>,
    key: u32,
    page: u64,
    kind: u16,
) -> Result<i32, Errno> {
    let offset = page.saturating_mul(raven_pager::PAGE_SIZE as u64);
    let packet = if kind == raven_pager::PAGE_IN {
        PagerPacket::page_in(key, offset)
    } else {
        PagerPacket::page_out(key, offset)
    };
    let mut bytes = [0u8; raven_pager::PACKET_SIZE];
    packet.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    let mut scheme = SchemePacket::request(Opcode::Call, next_request_id(), 0);
    scheme.trace_id = current_trace_id();
    scheme.data_len = raven_pager::PACKET_SIZE as u32;
    scheme
        .data
        .get_mut(..raven_pager::PACKET_SIZE)
        .ok_or(Errno::EINVAL)?
        .copy_from_slice(&bytes);
    let request = PendingRequest::new(
        Arc::clone(client),
        server,
        None,
        Opcode::Call,
        scheme,
        RequestBuffers::default(),
    )?;
    submit(&request)?;
    let (status, _) = wait(client, &request)?;
    Ok(status)
}

/// Send one kernel managed page request to the provider and wait for the reply.
///
/// The provider is the page owner registered by `FILE_BACKING_CTL`; the packet carries the exact
/// `{provider, ino, incarnation, backing, seq, page, token}` identity. The request is tagged with
/// the backing object and page so `FILE_BACKING_CTL/PAGE_BYTES` can stage the exact body under the
/// live request, and a failure or cancellation discards it.
pub fn managed_call_key(
    client: &Arc<Process>,
    server: Arc<Process>,
    packet: raven_pager::managed::ManagedPacket,
    object: Shared<MemObject>,
    generation: u64,
    size: u64,
) -> Result<i32, Errno> {
    let managed = crate::syscall::file_backing::ManagedPageRequest::admit(
        &object, &packet, generation, size,
    )?;
    drop(object);
    const _: () = assert!(MANAGED_SIZE <= protocol::MAX_DATA);
    let mut bytes = [0u8; MANAGED_SIZE];
    let length = packet.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    let mut scheme = SchemePacket::request(Opcode::Call, next_request_id(), 0);
    scheme.trace_id = current_trace_id();
    scheme.data_len = u32::try_from(length).map_err(|_| Errno::EINVAL)?;
    let target = scheme.data.get_mut(..length).ok_or(Errno::EINVAL)?;
    let source = bytes.get(..length).ok_or(Errno::EINVAL)?;
    target.copy_from_slice(source);
    let request = PendingRequest::new(
        Arc::clone(client),
        server,
        None,
        Opcode::Call,
        scheme,
        RequestBuffers::default(),
    )?;
    *request.managed.lock() = Some(managed);
    if let Err(error) = submit(&request) {
        request.fail(error);
        return Err(error);
    }
    match wait(client, &request) {
        Ok((status, _)) => Ok(status),
        Err(error) => {
            request.cancel();
            Err(error)
        }
    }
}

/// Receive the next request packet; returns a server-side request handle.
pub fn recv(caller: &Arc<Process>, packet_address: u64, capacity: u64) -> Result<Handle, Errno> {
    if capacity < PACKET_SIZE as u64 {
        return Err(Errno::EINVAL);
    }
    if caller.schemes.lock().is_empty() {
        return Err(Errno::EINVAL);
    }
    loop {
        // Last-close and pager-release notifications can be produced by a drop in the deep SEND
        // or unmap path; submit them here, where the stack is shallow, before looking for the
        // next request.
        let close = drain_close_notices(caller);
        let pager = drain_pager_work(caller);
        if let Some((request, handle)) = dequeue(caller)? {
            let Some(handle) = handle else {
                request.release_captures();
                continue;
            };
            if let Err(error) = deliver(caller, &request, packet_address) {
                retire(caller, handle);
                return Err(error);
            }
            return Ok(handle);
        }
        // Never block on an idle queue with a notice still awaiting memory.
        close?;
        pager?;

        if crate::memory::paging::cmdline()
            .split_ascii_whitespace()
            .any(|token| token == "e06-ipccheck")
        {
            let (mut requests, mut grants) = (0usize, 0usize);
            caller
                .handles
                .lock()
                .for_each_live(|_, object, _, _| match object {
                    Object::SchemeRequest(_) => requests = requests.saturating_add(1),
                    Object::FileMapGrant(_) => grants = grants.saturating_add(1),
                    _ => {}
                });
            let donations = sched::current_thread()
                .map_or(0, |thread| crate::sync::donation_call_count(thread.tid));
            let active = caller.active_requests.lock().len();
            let captures = caller.capture_slots.lock().stats().captures;
            crate::kprintln!(
                "e06: ipc idle requests={requests} active={active} grants={grants} donations={donations} captures={captures}"
            );
        }

        let token = sched::begin_block()?;
        let queued = {
            let queue = caller.scheme_queue.lock();
            if !queue.is_empty() {
                drop(queue);
                sched::end_block(token);
                continue;
            }
            // Deferred producers wake this same queue but do not append
            // to scheme_queue. Close the gap between draining and sleeping.
            let queued = caller.scheme_waiters.enqueue_if(caller.id, 0, || {
                Ok(PAGER_WORK
                    .lock()
                    .get(&caller.id)
                    .is_none_or(Queue::is_empty)
                    && CLOSE_NOTICES
                        .lock()
                        .get(&caller.id)
                        .is_none_or(|q| q.notices.is_empty()))
            });
            drop(queue);
            queued
        };
        match queued {
            Ok(true) => {
                let _ = sched::block_current();
            }
            Ok(false) => {}
            Err(error) => {
                sched::end_block(token);
                return Err(error);
            }
        }
        sched::end_block(token);
    }
}

/// Send a response for a server-side request handle.
pub fn send(
    caller: &Arc<Process>,
    request_handle: Handle,
    packet_address: u64,
    length: u64,
) -> Result<(), Errno> {
    if length < PACKET_SIZE as u64 {
        return Err(Errno::EINVAL);
    }
    let trace = super::trace_k147() && K147_SEND.fetch_add(1, Ordering::Relaxed) < 64;
    let trace_start = if trace { crate::time::now_ns() } else { 0 };
    let mut bytes = [0u8; PACKET_SIZE];
    let source = UserSlice::new(packet_address, PACKET_SIZE as u64)?;
    crate::usercopy::copy_from_user_prepared(&mut bytes, source)?;
    let mut packet = protocol::decode(&bytes).map_err(|_| Errno::EPROTO)?;
    let request = {
        let handles = caller.handles.lock();
        match handles.get(request_handle, Rights::WRITE)? {
            Object::SchemeRequest(request) => request.clone(),
            _ => return Err(Errno::EBADF),
        }
    };
    if !Arc::ptr_eq(&request.server, caller) {
        return Err(Errno::EACCES);
    }
    if request.internal.is_none() {
        packet.validate(true).map_err(|_| Errno::EPROTO)?;
    }
    if packet.request_id != request.id || packet.opcode != request.opcode.as_u16() {
        return Err(Errno::EPROTO);
    }
    caller.last_send_id.store(request.id, Ordering::Relaxed);
    if request.done.load(Ordering::Acquire) {
        if crate::memory::paging::cmdline()
            .split_ascii_whitespace()
            .any(|token| token == "s40-teardowncheck")
        {
            crate::kprintln!(
                "s40: late send id={} refs={} cancelled={}",
                request.id,
                Shared::strong_count(&request),
                request.cancelled.load(Ordering::Acquire)
            );
        }
        // The client died (the teardown completed the request with EIO) or the request was
        // cancelled before this reply. The server has now acknowledged it, so retire the
        // server-side handle and release the capture that cancellation deliberately kept mapped
        // for this late touch. Without this, every client death with a held request would leak
        // one capture slot until the server exits.
        retire(caller, request_handle);
        if crate::memory::paging::cmdline()
            .split_ascii_whitespace()
            .any(|token| token == "s40-teardowncheck")
        {
            crate::kprintln!(
                "s40: late send retired refs={}",
                Shared::strong_count(&request)
            );
        }
        return Err(Errno::EIO);
    }
    if request.opcode == Opcode::Open
        && request.file.as_ref().is_some_and(|file| file.execute_only)
        && packet.attach_count != 0
    {
        request.fail(Errno::EPROTO);
        retire(caller, request_handle);
        return Err(Errno::EPROTO);
    }
    let (input, output) = request.capacities();
    let bounds = if let Some(contract) = request.internal {
        contract.result(&packet)
    } else {
        protocol::reply_result(request.opcode, input, output, &packet)
    };
    let result = match bounds {
        Ok(result) => result,
        Err(_) => {
            // Strict policy: a successful reply that claims more than the request capacity is a
            // protocol error. Complete the client, otherwise it would wait forever.
            request.fail(Errno::EPROTO);
            retire(caller, request_handle);
            return Err(Errno::EPROTO);
        }
    };
    let grant = if let Some(InternalReply::FileMap {
        offset,
        len,
        protection,
    }) = request.internal
        && packet.status == 0
    {
        match collect_kernel_grant(caller, &packet, offset, len, protection) {
            Ok(grant) => Some(grant),
            Err(error) => {
                request.fail(Errno::EPROTO);
                retire(caller, request_handle);
                return Err(error);
            }
        }
    } else {
        None
    };
    if request.internal.is_none() {
        let installed =
            install_attachments(caller, &request, &mut packet).inspect_err(|&error| {
                request.fail(error);
                retire(caller, request_handle);
            })?;
        if let Err(error) = write_reply_buffer(&request, &packet) {
            rollback_attachments(&request.client, &installed);
            request.fail(error);
            retire(caller, request_handle);
            return Err(error);
        }
    }
    if request.opcode == Opcode::Open
        && packet.status == 0
        && let Some(file) = request.file.as_ref()
    {
        file.server_cookie
            .store(packet.server_cookie, Ordering::Release);
        if let Some(binding) = request.binding.lock().as_ref()
            && let Some(target) = binding.final_ofd.as_ref()
        {
            *file.exec_origin.lock() = Some(super::mount::ExecOrigin {
                mount: Arc::clone(&target.mount),
                file: target.file.clone(),
                lineage: target.lineage.clone(),
            });
        }
    }
    let status = packet.status;
    let trace_pager = request.opcode == Opcode::Call
        && request.file.is_none()
        && Arc::ptr_eq(&request.client, caller)
        && crate::memory::uspace::trace_file_leaves();
    let writeback = if trace_pager {
        request
            .managed
            .lock()
            .as_ref()
            .map(|request| request.page())
    } else {
        None
    };
    // The reply is part of the same trace as its request: carry the request's trace id back so
    // the id survives the full call/reply cycle.
    packet.trace_id = request.info.trace_id;
    let completed = request.complete_at(
        status,
        result,
        Some(packet),
        sched::current_thread().map_or(0, |thread| thread.tid),
        grant,
    );
    retire(caller, request_handle);
    if let Some(page) = writeback {
        crate::kprintln!(
            "file-writeback: provider={} page={page} status={}",
            caller.id,
            request.status.load(Ordering::Acquire)
        );
    } else if trace_pager {
        crate::syscall::file_backing::trace_release(caller, status);
    }
    // SEND finished: clear the inherited trace id so the server's later requests are untraced
    // unless they adopt their own caller.
    if let Some(thread) = sched::current_thread() {
        thread.trace_id.store(0, Ordering::Release);
    }
    if trace {
        crate::kprintln!(
            "k147 send id={} status={} result={} total={}",
            request.id,
            status,
            result,
            crate::time::now_ns().saturating_sub(trace_start)
        );
    }
    if !completed && request.internal.is_some() {
        return Err(Errno::EIO);
    }
    Ok(())
}

/// Remove a completed request from the server's accounting and close its request handle.
fn retire(server: &Arc<Process>, request_handle: Handle) {
    // The handle close hook owns active-list retirement.
    let _ = crate::event::close_handle(server, request_handle);
}

/// Validate the single grant against the kernel's original mapping request.
fn collect_kernel_grant(
    server: &Arc<Process>,
    packet: &SchemePacket,
    offset: u64,
    len: u64,
    protection: u32,
) -> Result<KernelGrant, Errno> {
    use raven_abi::types::prot;

    let attachment = packet.attach[0];
    let (object, rights, _) =
        crate::syscall::handle_xfer::clone_transferable(server, Handle(attachment.handle))
            .map_err(|_| Errno::EPROTO)?;
    let Object::FileMapGrant(grant) = object else {
        return Err(Errno::EPROTO);
    };
    let rights = attachment_rights(rights, attachment.rights_mask);
    let mut ceiling = u8::try_from(grant.max_prot).map_err(|_| Errno::EPROTO)?;
    if !rights.contains(Rights::EXEC) {
        ceiling &= !(prot::EXEC as u8);
    }
    let protection = u8::try_from(protection).map_err(|_| Errno::EPROTO)?;
    if !rights.contains(Rights::READ.union(Rights::MAP))
        || protection & !ceiling != 0
        || !grant.admits(offset, len, false, protection)
    {
        return Err(Errno::EPROTO);
    }
    Ok((grant, ceiling))
}

fn install_attachments(
    server: &Arc<Process>,
    request: &Shared<PendingRequest>,
    packet: &mut SchemePacket,
) -> Result<[Option<Handle>; 4], Errno> {
    let count = usize::try_from(packet.attach_count).map_err(|_| Errno::EPROTO)?;
    // A data-only reply has no handles to install or lineage nodes to
    // publish. Do not contend with the client's descriptor operations.
    if count == 0 {
        return Ok([None; 4]);
    }
    let mut source = [None, None, None, None];
    let mut index = 0usize;
    while index < count {
        let attachment = packet.attach.get(index).ok_or(Errno::EPROTO)?;
        let slot = source.get_mut(index).ok_or(Errno::EPROTO)?;
        *slot = Some(crate::syscall::handle_xfer::clone_transferable(
            server,
            Handle(attachment.handle),
        )?);
        index = index.saturating_add(1);
    }
    // A managed mapping outlives both its descriptor and grant handle. Preserve the
    // namespace OFD's existing mount lease before the reply exposes the grant; the
    // exact grant is already retained by VM split/fork/unmap.
    if request.opcode == Opcode::Call
        && let Some(file) = request.file.as_ref()
    {
        for (object, _, _) in source.iter().flatten() {
            if let Object::FileMapGrant(grant) = object {
                grant.retain_origin(file);
            }
        }
    }
    let mut installed = [None; 4];
    let mut failure = None;
    {
        let mut client = request.client.handles.lock();
        index = 0;
        while index < count {
            let Some((object, rights, parent)) = source.get_mut(index).and_then(Option::take)
            else {
                failure = Some(Errno::EPROTO);
                break;
            };
            let Some(attachment) = packet.attach.get_mut(index) else {
                failure = Some(Errno::EPROTO);
                break;
            };
            let tracked = match &object {
                Object::Memory(memory)
                    if memory.has_release() && !memory.is_pager(&request.client) =>
                {
                    memory.add_client_ref();
                    Some(memory.clone())
                }
                _ => None,
            };
            match client.insert_derived(
                object,
                attachment_rights(rights, attachment.rights_mask),
                &parent,
            ) {
                Ok(handle) => {
                    attachment.handle = handle.0;
                    let Some(slot) = installed.get_mut(index) else {
                        failure = Some(Errno::EPROTO);
                        break;
                    };
                    *slot = Some(handle);
                }
                Err(error) => {
                    if let Some(memory) = tracked {
                        memory.remove_client_ref();
                    }
                    failure = Some(error);
                    break;
                }
            }
            index = index.saturating_add(1);
        }
    }
    if let Some(error) = failure {
        // The table lock is released: closing a handle runs the event close hook, which takes
        // the process handle table again.
        rollback_attachments(&request.client, &installed);
        return Err(error);
    }
    Ok(installed)
}

/// Put a non-Open reply's inline data and attachment pairs in the client reply buffer while its
/// capture is still mapped into the server. `SEND` rolls back newly installed handles if this
/// fails, so no unreachable client capabilities are left behind.
fn write_reply_buffer(
    request: &Shared<PendingRequest>,
    packet: &SchemePacket,
) -> Result<(), Errno> {
    let count = usize::try_from(packet.attach_count).map_err(|_| Errno::EPROTO)?;
    if request.opcode == Opcode::Open {
        if count == 0 {
            return Ok(());
        }
        if packet.flags & REPLY_HANDLE != 0 && count == 1 {
            return Ok(());
        }
        return Err(Errno::E2BIG);
    }

    let (capture_address, mut data_len, capacity, copy_data) = {
        let request_packet = &request.info;
        let buffers = request.buffers.lock();
        match request.opcode {
            Opcode::Read => (
                buffers.buffer.as_ref().map(capture::Capture::address),
                packet.buffer_len,
                request_packet.buffer_len,
                false,
            ),
            // A `Call` reply without attachments keeps the S11 semantics: the server already
            // wrote the response buffer itself, so inline data is not kernel-delivered.
            Opcode::Call => (
                buffers.response.as_ref().map(capture::Capture::address),
                if count == 0 {
                    0
                } else {
                    u64::from(packet.data_len)
                },
                request_packet.response_len,
                true,
            ),
            Opcode::Fstat => (
                buffers.response.as_ref().map(capture::Capture::address),
                u64::from(packet.data_len),
                request_packet.response_len,
                true,
            ),
            Opcode::FsNode => {
                // `buffer_len` covers the typed header plus the installed pairs; the pair bytes
                // begin immediately after the header.
                let pairs = u64::try_from(count).unwrap_or(0).saturating_mul(8);
                (
                    buffers.response.as_ref().map(capture::Capture::address),
                    packet.buffer_len.saturating_sub(pairs),
                    request_packet.response_len,
                    false,
                )
            }
            Opcode::Write | Opcode::Close | Opcode::Dup | Opcode::Seek | Opcode::Cancel => {
                if count == 0 {
                    return Ok(());
                }
                return Err(Errno::E2BIG);
            }
            Opcode::Open => return Err(Errno::EPROTO),
        }
    };
    // Fstat without a captured buffer keeps the S11 truncation semantics: no bytes delivered.
    if request.opcode == Opcode::Fstat && capture_address.is_none() {
        data_len = 0;
    }
    let pairs_len = u64::try_from(count)
        .map_err(|_| Errno::E2BIG)?
        .checked_mul(8)
        .ok_or(Errno::E2BIG)?;
    let total = data_len.checked_add(pairs_len).ok_or(Errno::E2BIG)?;
    if total > capacity {
        return Err(Errno::E2BIG);
    }
    if total == 0 {
        return Ok(());
    }
    let start = capture_address.ok_or(Errno::E2BIG)?;
    if copy_data && data_len > 0 {
        let bytes = packet.data_bytes();
        copy_to_user(UserSlice::new(start, data_len)?, bytes)?;
    }
    if count == 0 {
        return Ok(());
    }
    let mut pairs = [0u8; 32];
    let mut index = 0usize;
    while index < count {
        let attachment = packet.attach.get(index).ok_or(Errno::EPROTO)?;
        let offset = index.saturating_mul(8);
        let handle = attachment.handle.to_le_bytes();
        let mask = attachment.rights_mask.to_le_bytes();
        let handle_destination = pairs
            .get_mut(offset..offset.saturating_add(4))
            .ok_or(Errno::EPROTO)?;
        handle_destination.copy_from_slice(&handle);
        let mask_destination = pairs
            .get_mut(offset.saturating_add(4)..offset.saturating_add(8))
            .ok_or(Errno::EPROTO)?;
        mask_destination.copy_from_slice(&mask);
        index = index.saturating_add(1);
    }
    let destination = start.checked_add(data_len).ok_or(Errno::E2BIG)?;
    let length = usize::try_from(pairs_len).map_err(|_| Errno::E2BIG)?;
    copy_to_user(
        UserSlice::new(destination, pairs_len)?,
        pairs.get(..length).ok_or(Errno::EPROTO)?,
    )
}

fn rollback_attachments(client: &Arc<Process>, installed: &[Option<Handle>; 4]) {
    for handle in installed.iter().flatten() {
        let _ = crate::event::close_handle(client, *handle);
    }
}

type Delivery = (Shared<PendingRequest>, Option<Handle>);

/// Move ownership from the server queue to its active list and handle
/// table atomically. In particular a one-way close or pager release has
/// no client that can resend it if the receiver is out of slots. Keep it
/// at the head on ENOMEM/EMFILE. The handle table precedes the queue, as
/// in event readiness; no completion, usercopy or wake under these locks.
fn dequeue(server: &Process) -> Result<Option<Delivery>, Errno> {
    let mut handles = server.handles.lock();
    let mut active = server.active_requests.lock();
    let mut queue = server.scheme_queue.lock();
    let Some(front) = queue.front() else {
        return Ok(None);
    };
    let handle = if front.cancelled.load(Ordering::Acquire) || front.done.load(Ordering::Acquire) {
        None
    } else {
        active.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        let handle = handles.insert(Object::SchemeRequest(front.clone()), Rights::WRITE)?;
        active.push(front.clone());
        Some(handle)
    };
    Ok(queue.pop_front().map(|request| (request, handle)))
}

fn deliver(
    caller: &Arc<Process>,
    request: &Shared<PendingRequest>,
    packet_address: u64,
) -> Result<(), Errno> {
    let trace = super::trace_k147() && K147_DELIVER.fetch_add(1, Ordering::Relaxed) < 64;
    let trace_start = if trace { crate::time::now_ns() } else { 0 };
    caller.last_recv_id.store(request.id, Ordering::Relaxed);
    let mut bytes = [0u8; PACKET_SIZE];
    if let Err(error) = request.encode_request(&mut bytes) {
        request.fail(error);
        return Err(error);
    }
    let destination = match UserSlice::new(packet_address, PACKET_SIZE as u64) {
        Ok(destination) => destination,
        Err(error) => {
            // K2: the request was already removed from the server queue. Complete the client
            // with EPROTO instead of leaving it blocked forever on an invalid destination.
            request.fail(Errno::EPROTO);
            return Err(error);
        }
    };
    if let Err(error) = crate::usercopy::copy_to_user_prepared(destination, &bytes) {
        request.fail(Errno::EPROTO);
        return Err(error);
    }
    // Only successful delivery adopts the caller's trace and priority.
    if let Some(thread) = sched::current_thread() {
        thread
            .trace_id
            .store(request.info.trace_id, Ordering::Release);
        request.begin_donation(&thread);
    }
    crate::syscall::dtrace::context::request_event(
        request.dtrace,
        4,
        sched::current_thread().map_or(0, |thread| thread.tid),
        0,
        0,
    );
    if trace {
        crate::kprintln!(
            "k147 deliver id={} total={}",
            request.id,
            crate::time::now_ns().saturating_sub(trace_start)
        );
    }
    Ok(())
}

fn submit(request: &Shared<PendingRequest>) -> Result<(), Errno> {
    // Reserve the single client wait before exposing any buffers.
    request.waiters.reserve_waiter()?;
    submit_checked(request, true)
}

fn submit_kernel_request(
    caller: &Arc<Process>,
    request: &Shared<PendingRequest>,
) -> Result<(i32, u64), Errno> {
    submit(request)?;
    wait(caller, request)
}

/// Enqueue one close notification without the client-request cap: the last-close handoff must
/// not be dropped because the dying process has many other requests in flight.
fn submit_close(request: &Shared<PendingRequest>) -> Result<(), Errno> {
    submit_checked(request, false)
}

fn submit_checked(request: &Shared<PendingRequest>, bounded: bool) -> Result<(), Errno> {
    // Hold the server state lock while enqueueing: `notify_exit` marks the process Exited under
    // the same lock and only then drains the queue, so a request cannot be pushed into a dead
    // server's queue after the drain.
    let state = request.server.state.lock();
    if *state != process::ProcessState::Running {
        crate::syscall::dtrace::context::request_event(
            request.dtrace,
            8,
            0,
            i32::from(Errno::EIO.0),
            0,
        );
        return Err(Errno::EIO);
    }
    // Bound the client's outstanding list independently of the delivery queue. A client that
    // loops one-way CLOSE/DUP against a slow server cannot grow kernel memory without limit.
    {
        let mut client_requests = request.client.client_requests.lock();
        if bounded && client_requests.len() >= MAX_CLIENT_REQUESTS {
            crate::syscall::dtrace::context::request_event(
                request.dtrace,
                8,
                0,
                i32::from(Errno::EAGAIN.0),
                0,
            );
            return Err(Errno::EAGAIN);
        }
        client_requests.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        let mut queue = request.server.scheme_queue.lock();
        queue.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        client_requests.push(request.clone());
        queue.push_back(request.clone());
        drop(client_requests);
        crate::syscall::dtrace::context::request_event(request.dtrace, 3, 0, 0, 0);
    }
    request
        .client
        .last_submit_id
        .store(request.id, Ordering::Relaxed);
    drop(state);
    request
        .server
        .scheme_waiters
        .wake(request.server.id, 0, usize::MAX);
    crate::event::notify_source(Arc::as_ptr(&request.server) as usize as u64);
    Ok(())
}

fn ensure_server(server: &Arc<Process>) -> Result<(), Errno> {
    let state = server.state.lock();
    if *state == process::ProcessState::Running {
        Ok(())
    } else {
        Err(Errno::EIO)
    }
}

fn send_cancel(caller: &Arc<Process>, request: &Shared<PendingRequest>) -> Result<(), Errno> {
    let original = &request.info;
    let mut packet = SchemePacket::request(Opcode::Cancel, next_request_id(), original.file_id);
    packet.offset = request.id;
    packet.trace_id = original.trace_id;
    let cancel = PendingRequest::new(
        Arc::clone(caller),
        Arc::clone(&request.server),
        None,
        Opcode::Cancel,
        packet,
        RequestBuffers::default(),
    )
    .inspect_err(|_| request.cancel())?;
    if let Err(error) = submit_checked(&cancel, false) {
        request.cancel();
        return Err(error);
    }
    Ok(())
}

fn wait(caller: &Arc<Process>, request: &Shared<PendingRequest>) -> Result<(i32, u64), Errno> {
    wait_for_completion(caller, request).inspect_err(|_| {
        if !request.done.load(Ordering::Acquire) {
            request.cancel();
        }
    })
}

/// Kernel captures never copy back from a cancelled request. Their client can leave immediately
/// while a delivered buffer remains live until the provider retires its handle.
fn interrupt_wait(caller: &Arc<Process>, request: &Shared<PendingRequest>) -> Result<bool, Errno> {
    if request.internal.is_some() {
        if request.cancel_with(Errno::EINTR) {
            let _ = send_cancel(caller, request);
        }
        return Ok(true);
    }
    send_cancel(caller, request)?;
    Ok(false)
}

fn wait_for_completion(
    caller: &Arc<Process>,
    request: &Shared<PendingRequest>,
) -> Result<(i32, u64), Errno> {
    let mut cancellation_sent = false;
    loop {
        if request.done.load(Ordering::Acquire) {
            break;
        }
        let token = if cancellation_sent {
            sched::begin_block()?
        } else {
            sched::begin_block_interruptible()?
        };
        if request.done.load(Ordering::Acquire) {
            sched::end_block(token);
            break;
        }
        if !cancellation_sent && sched::take_kick() {
            sched::end_block(token);
            if request.done.load(Ordering::Acquire) {
                break;
            }
            if interrupt_wait(caller, request)? {
                break;
            }
            cancellation_sent = true;
            continue;
        }
        let queued = request
            .waiters
            .enqueue_if(request.id, 0, || Ok(!request.done.load(Ordering::Acquire)))
            .inspect_err(|_| sched::end_block(token))?;
        let mut kicked = false;
        if queued {
            let saved = crate::syscall::dtrace::context::wait_for(
                crate::syscall::dtrace::context::request_tag(request.dtrace),
                1,
            );
            let status = sched::block_current();
            crate::syscall::dtrace::context::wait_restore(saved);
            if let Some(thread) = sched::current_thread() {
                request.waiters.remove(request.id, 0, u64::from(thread.tid));
            }
            if !cancellation_sent {
                let take = sched::take_kick();
                // `block_current` consumes signal_wake when it returns EINTR, so `take_kick`
                // alone is false on the first wake; a retiring thread is not a signal cancel.
                kicked =
                    (status == Errno::EINTR.to_ret() && !sched::current_thread_retiring()) || take;
            }
        }
        sched::end_block(token);
        if kicked && !request.done.load(Ordering::Acquire) {
            if interrupt_wait(caller, request)? {
                break;
            }
            cancellation_sent = true;
        }
    }
    caller
        .client_requests
        .lock()
        .retain(|item| !Shared::ptr_eq(item, request));
    let status = request.status.load(Ordering::Acquire);
    if !model::valid_status(status) {
        return Err(Errno::EPROTO);
    }
    Ok((status, request.result_len.load(Ordering::Acquire)))
}

/// Deliver one `CLOSE` per server reference when the last kernel handle is released.
///
/// Called from an explicit `close` syscall (shallow context); the requests are queued before the
/// caller's next request.
fn close_notify(server: &Arc<Process>, id: u64, cookie: u64, count: u32) -> u32 {
    let client = process::current().unwrap_or_else(|| Arc::clone(server));
    close_requests(client, server, id, cookie, count)
}

pub(crate) fn reserve_close(server: &Arc<Process>) -> Result<Slot, Errno> {
    let mut queues = CLOSE_NOTICES.lock();
    if server.torn_down.load(Ordering::Acquire) {
        return Err(Errno::EIO);
    }
    let queue = queues
        .get_or_try_insert(server.id, || ServerCloseNotices {
            server: Arc::clone(server),
            notices: Queue::new(),
        })
        .map_err(|_| Errno::ENOMEM)?;
    let slot = queue.notices.reserve().map_err(|_| Errno::ENOMEM);
    if slot.is_err() && queue.notices.unused() {
        queues.remove(&server.id);
    }
    slot
}

/// Queue a last-close notification for a server-side drain.
///
/// `SchemeFile::drop` can run inside the deep `SEND` path when an in-flight request is the last
/// holder; building requests there overflows the kernel stack. Only the owning server drains the
/// notice, before it takes its next request.
pub(crate) fn defer_close(server: &Arc<Process>, slot: Slot, id: u64, cookie: u64, count: u32) {
    let client = process::current().map(|client| Arc::downgrade(&client));
    let notice = CloseNotice {
        client,
        id,
        cookie,
        count,
    };
    {
        let mut queues = CLOSE_NOTICES.lock();
        let Some(queue) = queues.get_mut(&server.id) else {
            return; // Server teardown already consumed its reservations.
        };
        if count == 0 || server.exiting.load(Ordering::Acquire) {
            queue.notices.release(slot);
            if queue.notices.unused() {
                queues.remove(&server.id);
            }
            return;
        }
        queue.notices.push(&slot, notice);
    }
    server.scheme_waiters.wake_all();
    // The deferred close is a source transition: a server blocked in its event queue must see
    // it, not only a direct scheme waiter. Without this the slave's process-exit close leaves
    // the pty master without HUP (K495 rev 300, R3).
    crate::event::notify_source(Arc::as_ptr(server) as usize as u64);
}

/// A pending release consumes this reservation; a dirty resident retains
/// its reservation across writebacks. Server teardown drains both kinds.
pub(crate) struct PagerSlot {
    owner: u64,
    slot: Option<Slot>,
}

impl PagerSlot {
    pub(crate) fn reserve(server: &Arc<Process>) -> Result<Self, Errno> {
        let mut queues = PAGER_WORK.lock();
        if server.torn_down.load(Ordering::Acquire) {
            return Err(Errno::EIO);
        }
        let queue = queues
            .get_or_try_insert(server.id, Queue::new)
            .map_err(|_| Errno::ENOMEM)?;
        match queue.reserve() {
            Ok(slot) => Ok(Self {
                owner: server.id,
                slot: Some(slot),
            }),
            Err(_) => {
                if queue.unused() {
                    queues.remove(&server.id);
                }
                Err(Errno::ENOMEM)
            }
        }
    }
}

impl Drop for PagerSlot {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else { return };
        let mut queues = PAGER_WORK.lock();
        if let Some(queue) = queues.get_mut(&self.owner) {
            queue.release(slot);
            if queue.unused() {
                queues.remove(&self.owner);
            }
        }
    }
}

/// Queue one managed `FileRelease` for `server`.
///
/// The kernel pager object calls this at its last client handle/mapping. A drop can run inside
/// unmap, close or process teardown, so the packet is queued and the provider submits it from
/// `recv` on a shallow stack.
pub(crate) fn defer_pager_release(
    server: &Arc<Process>,
    mut slot: PagerSlot,
    packet: ManagedPacket,
) {
    if let Some(link) = slot.slot.take() {
        defer_pager_work(server, &link, PagerWork::Release(packet));
        notify_pager(server);
    }
}

/// Schedule one object, never a request per page from the exit stack.
/// The caller notifies the provider after unlocking the backing index.
pub(crate) fn defer_pager_writeback(
    server: &Arc<Process>,
    slot: &PagerSlot,
    object: &Shared<MemObject>,
) {
    if let Some(link) = &slot.slot {
        defer_pager_work(
            server,
            link,
            PagerWork::Writeback(Shared::downgrade(object)),
        );
    }
}

fn defer_pager_work(server: &Arc<Process>, slot: &Slot, work: PagerWork) {
    {
        // Pair with the teardown drain, including for a concurrent last
        // detach that already holds the server's weak reference.
        let mut queues = PAGER_WORK.lock();
        let Some(queue) = queues.get_mut(&server.id) else {
            return;
        };
        queue.push(slot, work);
    }
}

pub(crate) fn notify_pager(server: &Arc<Process>) {
    server.scheme_waiters.wake_all();
    crate::event::notify_source(Arc::as_ptr(server) as usize as u64);
}

/// Submit deferred work on the shallow receiving stack. Bound attempts
/// even if every object on the queue has become active again.
fn drain_pager_work(server: &Arc<Process>) -> Result<(), Errno> {
    let room = MAX_CLOSE_QUEUE.saturating_sub(server.scheme_queue.lock().len());
    for _ in 0..room {
        // A self-directed notification needs no client tracking or waiter.
        // Like deferred CLOSE, exclude other producers until publication;
        // reserve both allocations before consuming the provider's work.
        let state = server.state.lock();
        if *state != process::ProcessState::Running {
            return Err(Errno::EIO);
        }
        let (work, storage) = {
            let mut delivery = server.scheme_queue.lock();
            if delivery.len() >= MAX_CLOSE_QUEUE {
                break;
            }
            let mut queues = PAGER_WORK.lock();
            let Some(queue) = queues.get_mut(&server.id) else {
                break;
            };
            if queue.is_empty() {
                break;
            }
            delivery.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            let storage = SharedReservation::reserve().map_err(|_| Errno::ENOMEM)?;
            (queue.take_front(), storage)
        };
        let (packet, managed, _release) = match work {
            Some((slot, PagerWork::Release(packet))) => (
                packet,
                None,
                Some(PagerSlot {
                    owner: server.id,
                    slot: Some(slot),
                }),
            ),
            Some((_, PagerWork::Writeback(object))) => {
                let Some((packet, page)) = object
                    .upgrade()
                    .and_then(|object| crate::syscall::file_backing::take_writeback(&object))
                else {
                    continue;
                };
                (packet, Some(page), None)
            }
            None => break,
        };
        let mut bytes = [0u8; MANAGED_SIZE];
        if packet.encode(&mut bytes).is_err() {
            if let Some(mut page) = managed {
                page.complete(i32::from(Errno::EPROTO.0), false);
            }
            continue;
        }
        let mut scheme = SchemePacket::request(Opcode::Call, next_request_id(), 0);
        scheme.data_len = MANAGED_SIZE as u32;
        scheme.data[..MANAGED_SIZE].copy_from_slice(&bytes);
        let request = PendingRequest::construct(
            storage,
            Arc::clone(server),
            Arc::clone(server),
            None,
            Opcode::Call,
            scheme,
            RequestBuffers::default(),
            None,
            None,
        );
        *request.managed.lock() = managed;
        server.last_submit_id.store(request.id, Ordering::Relaxed);
        server.scheme_queue.lock().push_back(request);
        drop(state);
        notify_pager(server);
    }
    Ok(())
}

/// Withdraw an undelivered DUP notification from the server queue (client exit).
///
/// Returns true when the notification was still queued and was removed. A delivered DUP stays
/// with the server; its reference is then released by the client's CLOSE notification.
pub(crate) fn withdraw_undelivered_dup(request: &Shared<PendingRequest>) -> bool {
    let removed = {
        let mut queue = request.server.scheme_queue.lock();
        let before = queue.len();
        queue.retain(|queued| !Shared::ptr_eq(queued, request));
        queue.len() != before
    };
    if removed && let Some(file) = request.file.as_ref() {
        file.server_refs.fetch_sub(1, Ordering::AcqRel);
    }
    removed
}

/// True when the notice no longer names a live client.
fn notice_client_dead(notice: &CloseNotice) -> bool {
    match &notice.client {
        Some(client) => match client.upgrade() {
            Some(client) => client.torn_down.load(Ordering::Acquire),
            None => true,
        },
        None => false,
    }
}

/// Deferred last-close queue depth and dead-process references (S36b diagnostic).
///
/// Returns `(queued, dead_clients, dead_servers)` counted in notices. A growing queue with dead
/// clients means a notice outlived its client while waiting for the owning server to drain it.
pub fn close_notice_stats() -> (usize, usize, usize) {
    let queues = CLOSE_NOTICES.lock();
    let mut queued = 0usize;
    let mut dead_clients = 0usize;
    let mut dead_servers = 0usize;
    for queue in queues.values() {
        let count = queue.notices.len();
        queued = queued.saturating_add(count);
        if queue.server.torn_down.load(Ordering::Acquire) {
            dead_servers = dead_servers.saturating_add(count);
        }
        dead_clients = dead_clients.saturating_add(
            queue
                .notices
                .iter()
                .filter(|notice| notice_client_dead(notice))
                .count(),
        );
    }
    (queued, dead_clients, dead_servers)
}

/// Drop deferred last-close notices whose server is exiting.
///
/// A notice is the client's last word to a *live* server; once the server is gone there is no
/// receiver for it, and keeping the notice would keep the queue (and its client reference) alive
/// forever. Notices whose client died but whose server is still live stay queued so the server
/// still sees the final `CLOSE`.
pub(crate) fn on_process_exit(process: &Arc<Process>) {
    let trace = s918_trace();
    let mut queues = CLOSE_NOTICES.lock();
    let dropped = queues
        .get(&process.id)
        .map_or(0, |queue| queue.notices.len());
    let before_notices = queues
        .values()
        .map(|queue| queue.notices.len())
        .sum::<usize>();
    let dead_before = queues.get(&process.id).map_or(0, |queue| {
        queue
            .notices
            .iter()
            .filter(|notice| notice_client_dead(notice))
            .count()
    });
    if trace && dropped > 0 {
        crate::log::marker_line(format_args!(
            "s918: exit pid={} dropped={} before_notices={} before_dead_clients={}",
            process.id, dropped, before_notices, dead_before
        ));
    }
    queues.remove(&process.id);
    drop(queues);
    PAGER_WORK.lock().remove(&process.id);
    if trace && dropped > 0 {
        let (queued, dead_clients, dead_servers) = close_notice_stats();
        crate::log::marker_line(format_args!(
            "s918: exit pid={} dropped={} notices={} dead_clients={} dead_servers={}",
            process.id, dropped, queued, dead_clients, dead_servers
        ));
    }
}

/// K449 diagnostic: deferred last-close notices still queued.
#[cfg(target_arch = "x86_64")]
pub(crate) fn close_notice_count() -> usize {
    CLOSE_NOTICES
        .lock()
        .values()
        .map(|queue| queue.notices.len())
        .sum()
}

/// Work performed servicing one deferred-close notice, for the `s933` measurement.
///
/// `locks` counts acquisitions of the close-notice structure on the product path, `scans`
/// counts server-queue entries examined while locating the caller's queue, and `shifts` counts
/// elements moved by a front insertion/removal.
#[derive(Default)]
struct DrainStats {
    locks: usize,
    scans: usize,
    shifts: usize,
}

/// Per-drain close-notice totals used by the trace rows.
#[derive(Default)]
struct CloseNoticeCounts {
    refs: usize,
    own_refs: usize,
    own_bytes: usize,
    own_dead: usize,
}

/// Count the queued references and the caller's own retained bytes.
fn close_notice_counts(server: &Arc<Process>) -> CloseNoticeCounts {
    let queues = CLOSE_NOTICES.lock();
    let mut counts = CloseNoticeCounts {
        refs: 0,
        own_refs: 0,
        own_bytes: 0,
        own_dead: 0,
    };
    for queue in queues.values() {
        let refs = queue
            .notices
            .iter()
            .map(|notice| notice.count as usize)
            .sum::<usize>();
        counts.refs = counts.refs.saturating_add(refs);
        if queue.server.id == server.id {
            counts.own_refs = refs;
            counts.own_bytes = queue
                .notices
                .len()
                .saturating_mul(core::mem::size_of::<CloseNotice>());
            counts.own_dead = queue
                .notices
                .iter()
                .filter(|notice| notice_client_dead(notice))
                .count();
        }
    }
    counts
}

/// Take up to the available room from the front of `server`'s FIFO queue.
///
/// The keyed lookup visits only the caller's entry and the deque's front operations move no
/// elements, so the drain records no global scan and no front shift. References are returned in
/// creation order; the remainder stays at the head for the next drain.
fn take_close_notices(
    server: &Arc<Process>,
    stats: &mut DrainStats,
) -> Result<Vec<(CloseNotice, SharedReservation<PendingRequest>)>, Errno> {
    let mut taken = Vec::new();
    let mut delivery = server.scheme_queue.lock();
    let limit = MAX_CLOSE_QUEUE.saturating_sub(delivery.len());
    if limit == 0 {
        return Ok(taken);
    }
    let mut queues = CLOSE_NOTICES.lock();
    stats.locks = stats.locks.saturating_add(1);
    let Some(queue) = queues.get_mut(&server.id) else {
        return Ok(taken);
    };
    if queue.notices.is_empty() {
        return Ok(taken);
    }
    delivery.try_reserve(limit).map_err(|_| Errno::ENOMEM)?;
    drop(delivery);
    taken.try_reserve_exact(limit).map_err(|_| Errno::ENOMEM)?;
    // The keyed lookup visits only this entry and the deque's front operations move no element,
    // so `stats.scans` and `stats.shifts` stay zero; the instrumented baseline records the scan
    // and shift cost of the replaced vector path.
    while taken.len() < limit {
        let Some(notice) = queue.notices.front_mut() else {
            break;
        };
        let storage = match SharedReservation::reserve() {
            Ok(storage) => storage,
            Err(_) if !taken.is_empty() => break,
            Err(_) => return Err(Errno::ENOMEM),
        };
        taken.push((
            CloseNotice {
                client: notice.client.clone(),
                id: notice.id,
                cookie: notice.cookie,
                count: 1,
            },
            storage,
        ));
        notice.count = notice.count.saturating_sub(1);
        let finished = notice.count == 0;
        if finished {
            queue.notices.pop(|_| false);
        }
    }
    if queue.notices.unused() {
        queues.remove(&server.id);
    }
    Ok(taken)
}

/// Drain a bounded amount of this server's own deferred closes. Called at the top of the `RECV`
/// loop, before it takes the next request.
///
/// Only the receiving server's queue is visited; another server's backlog is never submitted by
/// this call. At most [`MAX_CLOSE_QUEUE`] close requests are added to the server queue, and the
/// rest of a notice stays queued in creation order so a cap can never discard a final close.
fn drain_close_notices(server: &Arc<Process>) -> Result<(), Errno> {
    let trace_s918 = s918_trace();
    let trace_s933 = s933_trace();
    let tracing = trace_s918 || trace_s933;
    let before = if tracing {
        close_notice_counts(server)
    } else {
        CloseNoticeCounts::default()
    };
    let own = before.own_refs;
    let foreign = before.refs.saturating_sub(before.own_refs);
    let mut stats = DrainStats::default();
    let mut submitted = 0usize;
    // Bound one batch by the room left in the server queue, taken from the FIFO front under a
    // single structure lock; the rest of a notice stays queued for later receives.
    // All producers take server.state before enqueue. A receiver can only
    // make more room. Deferred CLOSE has no waiting sender or capture, and
    // must survive client exit, so only the delivery queue owns the request.
    let state = server.state.lock();
    if *state != process::ProcessState::Running {
        return Err(Errno::EIO);
    }
    let taken = take_close_notices(server, &mut stats)?;
    for (notice, storage) in taken {
        let client = notice
            .client
            .as_ref()
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| Arc::clone(server));
        let mut packet = SchemePacket::request(Opcode::Close, next_request_id(), notice.id);
        packet.server_cookie = notice.cookie;
        let request = PendingRequest::construct(
            storage,
            client,
            Arc::clone(server),
            None,
            Opcode::Close,
            packet,
            RequestBuffers::default(),
            None,
            None,
        );
        request
            .client
            .last_submit_id
            .store(request.id, Ordering::Relaxed);
        server.scheme_queue.lock().push_back(request);
        submitted = submitted.saturating_add(1);
    }
    drop(state);
    if submitted != 0 {
        server.scheme_waiters.wake_all();
        crate::event::notify_source(Arc::as_ptr(server) as usize as u64);
    }
    if !tracing || own.saturating_add(foreign) == 0 {
        return Ok(());
    }
    let after = close_notice_counts(server);
    if trace_s918 {
        crate::log::marker_line(format_args!(
            "s918: recv pid={} own={} foreign={} submitted={} queued={} dead_clients={}",
            server.id, own, foreign, submitted, after.refs, after.own_dead
        ));
    }
    if trace_s933 {
        crate::log::marker_line(format_args!(
            "s933: recv pid={} own={} foreign={} submitted={} queued={} retained_bytes={} \
             scans={} shifts={} locks={} dead_clients={}",
            server.id,
            own,
            foreign,
            submitted,
            after.refs,
            after.own_bytes,
            stats.scans,
            stats.shifts,
            stats.locks,
            after.own_dead
        ));
    }
    Ok(())
}

fn close_requests(
    client: Arc<Process>,
    server: &Arc<Process>,
    id: u64,
    cookie: u64,
    count: u32,
) -> u32 {
    if count == 0 || !registry::owner_running(server) {
        return 0;
    }
    let mut remaining = count;
    while remaining > 0 {
        let mut packet = SchemePacket::request(Opcode::Close, next_request_id(), id);
        packet.server_cookie = cookie;
        let Ok(request) = PendingRequest::new(
            Arc::clone(&client),
            Arc::clone(server),
            None,
            Opcode::Close,
            packet,
            RequestBuffers::default(),
        ) else {
            break;
        };
        if submit_close(&request).is_err() {
            break;
        }
        remaining = remaining.saturating_sub(1);
    }
    count.saturating_sub(remaining)
}

fn status_errno(status: i32) -> Errno {
    if model::valid_status(status) && status != 0 {
        Errno(status as u16)
    } else {
        Errno::EIO
    }
}

/// Read a user path/name string.
pub fn user_string(
    address: u64,
    length: u64,
    maximum: usize,
) -> Result<alloc::string::String, Errno> {
    let length = usize::try_from(length).map_err(|_| Errno::EINVAL)?;
    if length == 0 {
        return Err(Errno::EINVAL);
    }
    if length > maximum {
        return Err(Errno::ENAMETOOLONG);
    }
    let mut buffer = alloc::vec![0u8; length];
    let source = UserSlice::new(address, u64::try_from(length).map_err(|_| Errno::EINVAL)?)?;
    crate::usercopy::copy_from_user_prepared(&mut buffer, source)?;
    // Reuse the owned bytes as the result string. `String::from_utf8` validates in place and keeps
    // the vector's allocation; `core::str::from_utf8(..).to_owned()` allocated a second buffer and
    // copied the path into it.
    let owned = buffer.as_ptr();
    let text = match alloc::string::String::from_utf8(buffer) {
        Ok(text) => text,
        Err(_) => {
            if crate::process::s919_trace() {
                crate::kprintln!("s919: pathname len={} invalid", length);
            }
            return Err(Errno::EINVAL);
        }
    };
    if crate::process::s919_trace() {
        crate::kprintln!(
            "s919: pathname len={} realloc={}",
            length,
            if text.as_ptr() == owned { 0 } else { 1 }
        );
    }
    Ok(text)
}
