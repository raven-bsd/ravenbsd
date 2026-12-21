// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `VFS_PATH_CTL` (0x102): typed root/cwd anchors, mount controls and stamped forwarding.
//!
//! `SET_CWD` pins a directory handle, `REQUEST_ANCHORS` returns the caller's own anchors,
//! `MOUNT_CTL` allocates and retires owner-only mount controls, `BIND_OFD` records the exact
//! provider OFD a live request may reach, and `FORWARD` submits one provider-facing `FsNode`
//! request only to that bound OFD, carrying the parent's authenticated stamp. `OPEN_AT`,
//! `GET_CWD` and the R05 byte-path walk remain; the legacy path producers are unchanged.

use core::sync::atomic::Ordering;

use alloc::sync::Arc;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_proto_fs::fsnode::{MAX_FSNODE_INPUT, OP_FSNODE};
use raven_proto_fs::path_ctl::PathCtl;
use raven_proto_fs::{Call, CallRequest};
use raven_usercopy::UserSlice;

use crate::ipc::mount::MountControl;
use crate::ipc::{
    PendingRequest, RequestBinding, file_from_handle, model,
    protocol::{MAX_TRANSFER, Opcode},
    registry, router,
};
use crate::process::handle::Object;
use crate::process::{self, Process, anchors};
use crate::syscall::SyscallFrame;
use crate::usercopy::{copy_from_user, copy_to_user};

/// Largest record this dispatcher copies from user space (the `FORWARD` record is 48 bytes).
const MAX_RECORD: usize = 64;
/// Largest provider response a nested `FsNode` call may capture (`DIR_READ` records included).
const MAX_FSNODE_RESPONSE: usize = 4096;
/// Smallest response that can hold one `FsNodeReply`.
const MIN_FSNODE_RESPONSE: usize = 36;
/// Highest valid `DT_*` node type in a `BIND_OFD` record.
const MAX_NODE_TYPE: u32 = 15;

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
        buffer.get_mut(..length).ok_or(Errno::EINVAL)?,
        UserSlice::new(frame.rsi, u64::try_from(length).map_err(|_| Errno::EINVAL)?)?,
    )?;
    let record = PathCtl::decode(op, buffer.get(..length).ok_or(Errno::EINVAL)?)
        .map_err(|error| error.errno())?;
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
        PathCtl::MountCtl {
            kind,
            target,
            mount,
            out,
        } => match kind {
            1 => mount_create(&caller, target, out, 0),
            2 => mount_close(&caller, mount),
            3 => mount_detach(&caller, mount),
            4 => mount_create(
                &caller,
                target,
                out,
                u32::try_from(mount).map_err(|_| Errno::EINVAL)?,
            ),
            _ => Err(Errno::EINVAL),
        },
        PathCtl::BindOfd {
            active_request,
            mount_ctl,
            target_file,
            node_type,
        } => bind_ofd(&caller, active_request, mount_ctl, target_file, node_type),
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
        PathCtl::OpenAt {
            dir,
            flags,
            mode,
            len,
            path,
        } => open_at(&caller, dir, flags, mode, len, path),
        PathCtl::GetCwd { cap, dst } => get_cwd(&caller, cap, dst),
    }
}

/// `OPEN_AT`: open an absolute byte path through a captured request buffer.
///
/// `dir` must be `Handle::NONE` in this cut and the path absolute; the directory-relative walk
/// is the R05 cut. The kernel copies and validates the bytes (scheme split, no NUL, no empty
/// component, component <= 255, path <= 4095), then captures the caller's buffer for the server.
/// A restricted chroot is refused until the walk can resolve against the pinned root.
pub(crate) fn open_at(
    caller: &Arc<Process>,
    dir: u32,
    flags: u32,
    mode: u32,
    len: u32,
    path: u64,
) -> Result<usize, Errno> {
    let length = usize::try_from(len).map_err(|_| Errno::EINVAL)?;
    if length == 0 || length > 4095 {
        return Err(Errno::EINVAL);
    }
    let mut bytes = alloc::vec![0u8; length];
    crate::process::fault_in_user_read(path, u64::from(len));
    copy_from_user(
        &mut bytes,
        UserSlice::new(path, u64::try_from(length).map_err(|_| Errno::EINVAL)?)?,
    )?;
    if bytes.contains(&0) || bytes.windows(2).any(|pair| pair == b"//") {
        return Err(Errno::EINVAL);
    }
    let mut component = 0usize;
    for byte in &bytes {
        if *byte == b'/' {
            component = 0;
        } else {
            component = component.saturating_add(1);
            if component > 255 {
                return Err(Errno::ENAMETOOLONG);
            }
        }
    }
    let slash = bytes.iter().position(|byte| *byte == b'/');
    let colon = bytes.iter().position(|byte| *byte == b':');
    let (scheme, suffix_offset) = match colon {
        Some(colon) if slash.is_none_or(|slash| colon < slash) => (
            bytes.get(..colon).ok_or(Errno::EINVAL)?,
            colon.checked_add(1).ok_or(Errno::EINVAL)?,
        ),
        _ => (b"file".as_slice(), 0),
    };
    if scheme.is_empty() || !scheme.is_ascii() {
        return Err(Errno::EINVAL);
    }
    let scheme = core::str::from_utf8(scheme).map_err(|_| Errno::EINVAL)?;
    if !model::valid_scheme_name(scheme) {
        return Err(Errno::EINVAL);
    }
    let suffix = bytes.get(suffix_offset..).ok_or(Errno::EINVAL)?;
    let absolute = suffix.starts_with(b"/");
    let state = anchors::get(caller.id);
    // A pinned root anchor makes `file:` paths resolve inside it. The root proxy travels in the
    // OPEN sidecar; vfsd strips a leading `/` and starts its walk at the pinned directory.
    let root_proxy = match state.root {
        Some(root) => {
            if !matches!(scheme, "file" | "vfs") {
                return Err(Errno::ENOSYS);
            }
            let file = file_from_handle(caller, root, Rights::NONE)?;
            let broker = registry::lookup(caller, "file")?;
            if file.server.id != broker.id {
                return Err(Errno::ENOSYS);
            }
            file.server_id()
        }
        None => 0,
    };
    let base_proxy = if root_proxy != 0 && absolute {
        root_proxy
    } else if absolute {
        0
    } else if matches!(scheme, "file" | "vfs") {
        let file = if dir != Handle::NONE.0 {
            file_from_handle(caller, Handle(dir), Rights::NONE)?
        } else {
            let Some(cwd) = anchors::get(caller.id).cwd else {
                return Err(Errno::ENOENT);
            };
            file_from_handle(caller, cwd, Rights::NONE)?
        };
        // The base must belong to the same registered file broker; the broker validates that
        // the proxy id names an open directory.
        let broker = registry::lookup(caller, "file")?;
        if file.server.id != broker.id {
            return Err(Errno::EINVAL);
        }
        file.server_id()
    } else {
        // Non-file schemes have no broker-relative base in this cut.
        return Err(Errno::ENOSYS);
    };
    let server = registry::lookup(caller, scheme)?;
    let provider = registry::provider(caller, scheme)?;
    let suffix_address = path
        .checked_add(u64::try_from(suffix_offset).map_err(|_| Errno::EINVAL)?)
        .ok_or(Errno::EINVAL)?;
    let suffix_len = u64::try_from(length.checked_sub(suffix_offset).ok_or(Errno::EINVAL)?)
        .map_err(|_| Errno::EINVAL)?;
    let handle = router::open_bytes(
        caller,
        server,
        provider,
        suffix_address,
        suffix_len,
        flags,
        mode,
        base_proxy,
        root_proxy,
    )?;
    Ok(handle.0 as usize)
}

/// `GET_CWD`: return the pinned cwd's absolute byte path into `dst`.
///
/// The path comes from the `file:` broker, which reverse-walks the pinned directory through its
/// provider parent links. A process with a restricted root anchor is refused until restricted
/// roots are pinned end to end; there is no safe global path to return for it.
fn get_cwd(caller: &Arc<Process>, cap: u32, dst: u64) -> Result<usize, Errno> {
    if cap == 0 {
        return Err(Errno::EINVAL);
    }
    let state = anchors::get(caller.id);
    let Some(cwd) = state.cwd else {
        return Err(Errno::ENOENT);
    };
    let root_proxy = match state.root {
        Some(root) => file_from_handle(caller, root, Rights::NONE)?.server_id(),
        None => 0,
    };
    let file = file_from_handle(caller, cwd, Rights::NONE)?;
    let request = CallRequest::new(Call::GetCwd);
    let mut bytes = [0u8; 64];
    let length = request.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    router::call_inline(
        caller,
        &file,
        bytes.get(..length).ok_or(Errno::EINVAL)?,
        dst,
        u64::from(cap),
        root_proxy,
    )
}

/// Validate a live, writable parent request served by `caller`.
fn live_parent(
    caller: &Arc<Process>,
    raw: u32,
) -> Result<raven_kmem::Shared<PendingRequest>, Errno> {
    let handle = Handle(raw);
    let object = caller.handles.lock().get(handle, Rights::NONE).cloned()?;
    let Object::SchemeRequest(parent) = object else {
        return Err(Errno::EINVAL);
    };
    if caller.handles.lock().get(handle, Rights::WRITE).is_err() {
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
    Ok(parent)
}

/// Resolve one owner-only mount-control handle.
fn mount_control(caller: &Arc<Process>, handle: Handle) -> Result<Arc<MountControl>, Errno> {
    let object = caller.handles.lock().get(handle, Rights::READ).cloned()?;
    let Object::MountControl(control) = object else {
        return Err(Errno::EINVAL);
    };
    if control.owner != caller.id {
        return Err(Errno::EPERM);
    }
    Ok(control)
}

/// `MOUNT_CTL` kind 1: create an owner-only control for `target` and write its boot-unique id.
///
/// The caller must own at least one live scheme registration: only a broker minted by
/// `SCHEME_REGISTER` can create mount controls. The syscall returns the control handle; `out`
/// receives the u64 mount id.
fn mount_create(caller: &Arc<Process>, target: u32, out: u64, policy: u32) -> Result<usize, Errno> {
    if policy & !(raven_abi::exec::MOUNT_NOEXEC | raven_abi::exec::MOUNT_NOSUID) != 0 {
        return Err(Errno::EINVAL);
    }
    let handle = Handle(target);
    let object = caller.handles.lock().get(handle, Rights::NONE).cloned()?;
    let Object::SchemeFile(file) = object else {
        return Err(Errno::EINVAL);
    };
    if caller.handles.lock().get(handle, Rights::READ).is_err() {
        return Err(Errno::EACCES);
    }
    let owns_scheme = caller.schemes.lock().iter().any(|server| server.is_live());
    if !owns_scheme {
        return Err(Errno::EPERM);
    }
    let control = MountControl::allocate(caller.id, file, policy)?;
    let id = control.id;
    let rights = Rights::READ.union(Rights::WRITE).union(Rights::DUP);
    let handle = caller
        .handles
        .lock()
        .insert(Object::MountControl(control), rights)?;
    copy_to_user(UserSlice::new(out, 8)?, &id.to_le_bytes())?;
    Ok(handle.0 as usize)
}

/// `MOUNT_CTL` kind 2: close the control only when no live request is bound through it.
fn mount_close(caller: &Arc<Process>, mount: u64) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(mount).map_err(|_| Errno::EINVAL)?);
    let control = mount_control(caller, handle)?;
    let mut busy = false;
    caller.handles.lock().for_each_live(|_, object, _, _| {
        let Object::SchemeRequest(request) = object else {
            return;
        };
        if request.done.load(Ordering::Acquire) || request.cancelled.load(Ordering::Acquire) {
            return;
        }
        if let Some(binding) = request.binding.lock().as_ref()
            && binding.mount == control.id
        {
            busy = true;
        }
    });
    if busy {
        return Err(Errno::EBUSY);
    }
    {
        let _authority = crate::process::exec::EXEC_AUTHORITY.lock();
        control.detached.store(true, Ordering::Release);
    }
    caller.handles.lock().close(handle)?;
    Ok(0)
}

/// `MOUNT_CTL` kind 3: detach the control from fresh binds while held references continue.
fn mount_detach(caller: &Arc<Process>, mount: u64) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(mount).map_err(|_| Errno::EINVAL)?);
    let control = mount_control(caller, handle)?;
    let _authority = crate::process::exec::EXEC_AUTHORITY.lock();
    control.detached.store(true, Ordering::Release);
    Ok(0)
}

/// `BIND_OFD`: record the exact provider OFD and node type for a live request.
fn bind_ofd(
    caller: &Arc<Process>,
    active_request: u32,
    mount_ctl: u32,
    target_file: u32,
    node_type: u32,
) -> Result<usize, Errno> {
    if node_type > MAX_NODE_TYPE {
        return Err(Errno::EINVAL);
    }
    let parent = live_parent(caller, active_request)?;
    let control = mount_control(caller, Handle(mount_ctl))?;
    if control.detached() {
        return Err(Errno::EPERM);
    }
    let target = Handle(target_file);
    // A final OFD may be write-only; binding only records identity, so it must not require
    // READ. The provider root binding still needs a readable root.
    let file = file_from_handle(
        caller,
        target,
        if node_type == 0 {
            Rights::READ
        } else {
            Rights::NONE
        },
    )?;
    if node_type == 0 {
        if !raven_kmem::Shared::ptr_eq(&file, &control.target) {
            return Err(Errno::EPERM);
        }
        let mut binding = parent.binding.lock();
        if binding
            .as_ref()
            .is_some_and(|binding| binding.final_ofd.is_some())
        {
            return Err(Errno::EINVAL);
        }
        *parent.fsnode_attach.lock() = None;
        *binding = Some(RequestBinding {
            mount: control.id,
            control,
            file,
            node_type: 0,
            final_ofd: None,
        });
        return Ok(0);
    }
    if parent.opcode != Opcode::Open {
        return Err(Errno::EINVAL);
    }
    if parent.fsnode_attach.lock().as_ref() != Some(&(control.id, target)) {
        return Err(Errno::EPERM);
    }
    if file.server.id != control.target.server.id || file.provider != control.target.provider {
        return Err(Errno::EPERM);
    }
    let lineage = caller.handles.lock().lineage_node(target)?;
    let mut binding = parent.binding.lock();
    let Some(existing) = binding.as_mut() else {
        return Err(Errno::EPERM);
    };
    if existing.final_ofd.is_some() || existing.mount != control.id {
        return Err(Errno::EINVAL);
    }
    file.node_type.store(node_type, Ordering::Release);
    existing.node_type = node_type;
    existing.final_ofd = Some(crate::ipc::mount::ExecOrigin {
        mount: control,
        file,
        lineage,
    });
    Ok(0)
}

/// Submit one provider-facing `FsNode` request authorized by a live bound parent request.
///
/// The parent must be live, writable, served by this broker, and carry a `BIND_OFD` binding to
/// exactly this target OFD; the bound control must not be detached. The child admission copies
/// the parent's authenticated `CreationStamp` directly in [`router::fsnode`], so no thread-local
/// delegation slot is involved and a failed child cannot taint the next request.
#[allow(clippy::too_many_arguments)] // The forwarded frame keeps its request and output fields.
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
    let input_len = usize::try_from(len).map_err(|_| Errno::EINVAL)?;
    let output_len = usize::try_from(out_len).map_err(|_| Errno::EINVAL)?;
    match operation {
        OP_FSNODE => {
            if input_len == 0
                || input_len > MAX_FSNODE_INPUT
                || !(MIN_FSNODE_RESPONSE..=MAX_FSNODE_RESPONSE).contains(&output_len)
            {
                return Err(Errno::EINVAL);
            }
        }
        value if value == Opcode::Call as u16 => {
            if input_len == 0 || u64::from(len) > MAX_TRANSFER || u64::from(out_len) > MAX_TRANSFER
            {
                return Err(Errno::EINVAL);
            }
        }
        _ => return Err(Errno::ENOSYS),
    }
    let parent = live_parent(caller, parent_request)?;
    let file = file_from_handle(caller, Handle(target), Rights::NONE)?;
    let mount = {
        let binding = parent.binding.lock();
        let Some(binding) = binding.as_ref() else {
            return Err(Errno::EPERM);
        };
        if binding.control.detached()
            || binding.final_ofd.is_some()
            || !raven_kmem::Shared::ptr_eq(&binding.file, &file)
        {
            return Err(Errno::EPERM);
        }
        binding.mount
    };
    if operation == OP_FSNODE {
        router::fsnode(
            caller,
            &file,
            (&parent, mount),
            input,
            u64::from(len),
            output,
            u64::from(out_len),
        )
    } else {
        router::forward_call(
            caller,
            &file,
            (&parent, mount),
            input,
            u64::from(len),
            output,
            u64::from(out_len),
        )
    }
}
