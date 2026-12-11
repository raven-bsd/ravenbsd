// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `VFS_PATH_CTL` (0x102): typed root/cwd anchors and stamped nested forwarding.
//!
//! R03 wires the anchor half and the broker's `FORWARD`: `SET_CWD` pins a directory handle,
//! `REQUEST_ANCHORS` returns the caller's own anchors, and `FORWARD` submits one provider-facing
//! `FsNode` request carrying the live parent request's authenticated stamp. `OPEN_AT`,
//! `GET_CWD`, `MOUNT_CTL` and `BIND_OFD` remain `ENOSYS` until the R05 cut; the legacy path
//! producers are unchanged.

use core::sync::atomic::Ordering;

use alloc::sync::Arc;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_proto_fs::fsnode::{MAX_FSNODE_INPUT, OP_FSNODE};
use raven_proto_fs::path_ctl::PathCtl;
use raven_usercopy::UserSlice;

use crate::ipc::{file_from_handle, protocol::Opcode, router};
use crate::process::handle::Object;
use crate::process::{self, anchors, Process};
use crate::syscall::SyscallFrame;
use crate::usercopy::{copy_from_user, copy_to_user};

/// Largest record this dispatcher copies from user space (the `FORWARD` record is 48 bytes).
const MAX_RECORD: usize = 64;
/// Largest provider response a nested `FsNode` call may capture (`DIR_READ` records included).
const MAX_FSNODE_RESPONSE: usize = 4096;
/// Smallest response that can hold one `FsNodeReply`.
const MIN_FSNODE_RESPONSE: usize = 36;

/// Dispatch one `VFS_PATH_CTL(op, record_ptr, record_len)` call.
pub fn dispatch(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let op = u32::try_from(frame.rdi).map_err(|_| Errno::EINVAL)?;
    let length = usize::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;
    if length == 0 || length > MAX_RECORD {
        return Err(Errno::EINVAL);
    }
    let mut buffer = [0u8; MAX_RECORD];
    copy_from_user(
        &mut buffer[..length],
        UserSlice::new(frame.rsi, u64::try_from(length).map_err(|_| Errno::EINVAL)?)?,
    )?;
    let record = PathCtl::decode(op, &buffer[..length]).map_err(|error| error.errno())?;
    match record {
        PathCtl::SetCwd { dir } => {
            if dir == Handle::NONE.0 {
                return Err(Errno::EINVAL);
            }
            let handle = Handle(dir);
            let _ = caller
                .handles
                .lock()
                .get(handle, Rights::READ)
                .map_err(|_| Errno::EBADF)?;
            let previous = anchors::set_cwd(caller.id, handle);
            if let Some(previous) = previous
                && previous.0 != dir
            {
                let _ = router::close(&caller, previous);
            }
            Ok(0)
        }
        PathCtl::RequestAnchors { request, out } => {
            if request != Handle::NONE.0 {
                return Err(Errno::ENOSYS);
            }
            let state = anchors::get(caller.id);
            let root = state.root.map_or(Handle::NONE.0, |handle| handle.0);
            let cwd = state.cwd.map_or(Handle::NONE.0, |handle| handle.0);
            let mut bytes = [0u8; 8];
            bytes[..4].copy_from_slice(&root.to_le_bytes());
            bytes[4..].copy_from_slice(&cwd.to_le_bytes());
            copy_to_user(
                UserSlice::new(out, u64::try_from(bytes.len()).map_err(|_| Errno::EINVAL)?)?,
                &bytes,
            )?;
            Ok(0)
        }
        PathCtl::Forward {
            parent_request,
            target,
            operation,
            len,
            input,
            out_len,
            output,
            ..
        } => forward(
            &caller,
            parent_request,
            target,
            operation,
            len,
            input,
            out_len,
            output,
        ),
        PathCtl::GetCwd { .. }
        | PathCtl::OpenAt { .. }
        | PathCtl::MountCtl { .. }
        | PathCtl::BindOfd { .. } => Err(Errno::ENOSYS),
    }
}

/// Submit one provider-facing `FsNode` request authorized by a live parent request.
///
/// The parent must be a writable request this broker is serving, still live, and admitted from
/// `OPEN`/`CALL`; the child operation is `FsNode` only in this cut. The child admission copies
/// the parent's authenticated `CreationStamp` directly in [`router::fsnode`], so no thread-local
/// delegation slot is involved and a failed child cannot taint the next request.
fn forward(
    caller: &Arc<Process>,
    parent_request: u32,
    target: u32,
    operation: u16,
    len: u32,
    input: u64,
    out_len: u32,
    output: u64,
) -> Result<usize, Errno> {
    if operation != OP_FSNODE {
        return Err(Errno::ENOSYS);
    }
    let input_len = usize::try_from(len).map_err(|_| Errno::EINVAL)?;
    let output_len = usize::try_from(out_len).map_err(|_| Errno::EINVAL)?;
    if input_len == 0
        || input_len > MAX_FSNODE_INPUT
        || output_len < MIN_FSNODE_RESPONSE
        || output_len > MAX_FSNODE_RESPONSE
    {
        return Err(Errno::EINVAL);
    }
    let parent_handle = Handle(parent_request);
    let object = caller
        .handles
        .lock()
        .get(parent_handle, Rights::NONE)
        .cloned()?;
    let Object::SchemeRequest(parent) = object else {
        return Err(Errno::EINVAL);
    };
    if caller.handles.lock().get(parent_handle, Rights::WRITE).is_err() {
        return Err(Errno::EPERM);
    }
    if parent.server.id != caller.id {
        return Err(Errno::EPERM);
    }
    if (parent.opcode != Opcode::Open && parent.opcode != Opcode::Call)
        || parent.done.load(Ordering::Acquire)
        || parent.cancelled.load(Ordering::Acquire)
    {
        return Err(Errno::EINVAL);
    }
    let file = file_from_handle(caller, Handle(target), Rights::NONE)?;
    router::fsnode(
        caller,
        &file,
        &parent,
        input,
        u64::from(len),
        output,
        u64::from(out_len),
    )
}
