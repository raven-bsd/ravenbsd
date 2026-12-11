// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `VFS_PATH_CTL` (0x102): typed root/cwd anchors and staged path control.
//!
//! R03 wires the anchor half only. `SET_CWD` pins a directory handle in the per-process anchor
//! table; `REQUEST_ANCHORS` with `request = Handle::NONE` returns the caller's own anchors; the
//! provider-facing `OPEN_AT`/`FORWARD`, the broker-only `MOUNT_CTL`/`BIND_OFD` and `GET_CWD`
//! remain `ENOSYS` until the R05 cut. The legacy path producers are unchanged.

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_proto_fs::path_ctl::PathCtl;
use raven_usercopy::UserSlice;

use crate::ipc::router;
use crate::process::{self, anchors};
use crate::syscall::SyscallFrame;
use crate::usercopy::{copy_from_user, copy_to_user};

/// Largest record this dispatcher copies from user space (the `FORWARD` record is 48 bytes).
const MAX_RECORD: usize = 64;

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
        PathCtl::GetCwd { .. }
        | PathCtl::OpenAt { .. }
        | PathCtl::Forward { .. }
        | PathCtl::MountCtl { .. }
        | PathCtl::BindOfd { .. } => Err(Errno::ENOSYS),
    }
}
