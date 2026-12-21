// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raw S11 syscall wrappers used by [`crate::RtKernel`].
//!
//! The register convention is the RavenBSD syscall ABI: number in `rax` (x86-64), `x8`
//! (aarch64) or `a7` (riscv64); arguments in the usual C argument registers. x86-64 declares the
//! full C clobber set because the kernel return path does not preserve scratch registers.

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, Rights};

// Share only the scalar ABI, without making every runtime/standalone tool link
// the host tracing model. This adapter intentionally uses only annotation subops.
#[path = "../../raven-dtrace-core/src/capture_abi.rs"]
#[allow(dead_code)]
pub(crate) mod capture_abi;

pub(crate) fn capture_annotation(op: usize, args: [usize; 5]) -> Result<usize, Errno> {
    checked(syscall6(
        capture_abi::CAPTURE,
        op,
        args[0],
        args[1],
        args[2],
        args[3],
        args[4],
    ))
}
use raven_proto_fs::path_ctl::{
    OP_BIND_OFD, OP_FORWARD, OP_GET_CWD, OP_MOUNT_CTL, OP_OPEN_AT, PathCtl,
};

/// Raw `pread(handle, buffer, len, offset)` number (PG-22; the ABI crate owns the enum value).
const PREAD: usize = 0x6b;
/// Raw `pwrite(handle, buffer, len, offset)` number.
const PWRITE: usize = 0x6c;
/// Raw `seek(handle, offset, whence) -> new_offset` number.
const SEEK: usize = 0x6d;

/// One raw syscall with up to six arguments.
#[inline(always)]
pub(crate) fn syscall6(
    number: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    #[cfg(target_arch = "x86_64")]
    {
        let result: isize;
        // SAFETY: the caller supplies a valid syscall number and arguments; the kernel validates
        // every pointer, handle and length.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") number => result,
                in("rdi") a0,
                in("rsi") a1,
                in("rdx") a2,
                in("r10") a3,
                in("r8") a4,
                in("r9") a5,
                clobber_abi("C"),
                options(nostack),
            );
        }
        result
    }
    #[cfg(target_arch = "aarch64")]
    {
        let result: usize;
        // SAFETY: the caller supplies a valid syscall number and arguments; the kernel validates
        // every pointer, handle and length.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") number,
                in("x0") a0,
                in("x1") a1,
                in("x2") a2,
                in("x3") a3,
                in("x4") a4,
                in("x5") a5,
                lateout("x0") result,
                options(nostack),
            );
        }
        result as isize
    }
    #[cfg(target_arch = "riscv64")]
    {
        let result: usize;
        // SAFETY: the caller supplies a valid syscall number and arguments; the kernel validates
        // every pointer, handle and length.
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") number,
                in("a0") a0,
                in("a1") a1,
                in("a2") a2,
                in("a3") a3,
                in("a4") a4,
                in("a5") a5,
                lateout("a0") result,
                options(nostack),
            );
        }
        result as isize
    }
}

fn checked(value: isize) -> Result<usize, Errno> {
    Errno::from_ret(value)
}

pub(crate) fn scheme_register(name: &str) -> Result<(), Errno> {
    scheme_register_handle(name).map(|_| ())
}

pub(crate) fn scheme_register_handle(name: &str) -> Result<Handle, Errno> {
    let value = checked(syscall6(
        Syscall::SCHEME_REGISTER as usize,
        name.as_ptr() as usize,
        name.len(),
        Handle::SELF_PROC.0 as usize,
        0,
        0,
        0,
    ))?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

/// The creation mode a mode-less caller supplies for a create.
///
/// This client entry has no mode argument, so a create through it is the documented legacy
/// `0666` request. The kernel forwards the mode it is given; it never substitutes one, so an
/// explicit `0000` from a caller that has a mode argument stays zero.
const CREATE_MODE_DEFAULT: u32 = 0o666;

pub(crate) fn open(path: &str, flags: u32) -> Result<Handle, Errno> {
    let value = checked(syscall6(
        Syscall::OPEN as usize,
        path.as_ptr() as usize,
        path.len(),
        flags as usize,
        CREATE_MODE_DEFAULT as usize,
        0,
        0,
    ))?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

pub(crate) fn read(handle: Handle, buffer: &mut [u8]) -> Result<usize, Errno> {
    checked(syscall6(
        Syscall::READ as usize,
        handle.0 as usize,
        buffer.as_mut_ptr() as usize,
        buffer.len(),
        0,
        0,
        0,
    ))
}

pub(crate) fn write(handle: Handle, buffer: &[u8]) -> Result<usize, Errno> {
    checked(syscall6(
        Syscall::WRITE as usize,
        handle.0 as usize,
        buffer.as_ptr() as usize,
        buffer.len(),
        0,
        0,
        0,
    ))
}

pub(crate) fn pread(handle: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
    checked(syscall6(
        PREAD,
        handle.0 as usize,
        buffer.as_mut_ptr() as usize,
        buffer.len(),
        offset as usize,
        0,
        0,
    ))
}

pub(crate) fn pwrite(handle: Handle, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
    checked(syscall6(
        PWRITE,
        handle.0 as usize,
        buffer.as_ptr() as usize,
        buffer.len(),
        offset as usize,
        0,
        0,
    ))
}

pub(crate) fn seek(handle: Handle, offset: i64, whence: u32) -> Result<u64, Errno> {
    let result = checked(syscall6(
        SEEK,
        handle.0 as usize,
        offset as isize as usize,
        whence as usize,
        0,
        0,
        0,
    ))?;
    u64::try_from(result).map_err(|_| Errno::EOVERFLOW)
}

pub(crate) fn close(handle: Handle) -> Result<(), Errno> {
    checked(syscall6(
        Syscall::CLOSE as usize,
        handle.0 as usize,
        0,
        0,
        0,
        0,
        0,
    ))
    .map(|_| ())
}

/// Drop one server-table handle without a scheme `CLOSE` round trip.
pub(crate) fn handle_close(handle: Handle) -> Result<(), Errno> {
    checked(syscall6(
        Syscall::HANDLE_CLOSE as usize,
        handle.0 as usize,
        0,
        0,
        0,
        0,
        0,
    ))
    .map(|_| ())
}

pub(crate) fn dup(handle: Handle, rights: u32) -> Result<Handle, Errno> {
    let value = checked(syscall6(
        Syscall::DUP as usize,
        handle.0 as usize,
        rights as usize,
        0,
        0,
        0,
        0,
    ))?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

/// Install a reduced duplicate of `source` in the scheme server that owns `file`.
pub(crate) fn handle_transfer_file(
    file: Handle,
    source: Handle,
    rights: Rights,
) -> Result<Handle, Errno> {
    let value = checked(syscall6(
        raven_abi::syscall::HANDLE_TRANSFER_FILE,
        file.0 as usize,
        source.0 as usize,
        rights.bits() as usize,
        0,
        0,
        0,
    ))?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

pub(crate) fn fstat(handle: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
    checked(syscall6(
        Syscall::FSTAT as usize,
        handle.0 as usize,
        out.as_mut_ptr() as usize,
        out.len(),
        0,
        0,
        0,
    ))
    .map(|_| ())
}

pub(crate) fn call(handle: Handle, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
    checked(syscall6(
        Syscall::CALL as usize,
        handle.0 as usize,
        request.as_ptr() as usize,
        request.len(),
        response.as_mut_ptr() as usize,
        response.len(),
        0,
    ))
}

/// Submit one provider-facing `FsNode` request authorized by a live parent request.
///
/// The kernel validates the parent, copies its authenticated caller stamp into the child
/// admission and submits opcode 12 to `target`. The request and response are bounded captured
/// buffers; the provider decodes the typed record.
pub(crate) fn fsnode(
    parent: Handle,
    target: Handle,
    request: &[u8],
    response: &mut [u8],
) -> Result<usize, Errno> {
    forward(
        parent,
        target,
        raven_proto_fs::fsnode::OP_FSNODE,
        request,
        response,
    )
}

/// Submit one ordinary `CALL` under the live parent's caller stamp.
pub(crate) fn forward_call(
    parent: Handle,
    target: Handle,
    request: &[u8],
    response: &mut [u8],
) -> Result<usize, Errno> {
    forward(
        parent,
        target,
        raven_ipc::protocol::Opcode::Call as u16,
        request,
        response,
    )
}

fn forward(
    parent: Handle,
    target: Handle,
    operation: u16,
    request: &[u8],
    response: &mut [u8],
) -> Result<usize, Errno> {
    let record = PathCtl::Forward {
        parent_request: parent.0,
        target: target.0,
        operation,
        flags: 0,
        len: u32::try_from(request.len()).map_err(|_| Errno::EINVAL)?,
        input: request.as_ptr() as u64,
        out_len: u32::try_from(response.len()).map_err(|_| Errno::EINVAL)?,
        output: response.as_mut_ptr() as u64,
    };
    let mut bytes = [0u8; 64];
    let length = record.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    checked(syscall6(
        raven_abi::syscall::VFS_PATH_CTL,
        OP_FORWARD as usize,
        bytes.as_ptr() as usize,
        length,
        0,
        0,
        0,
    ))
}

/// Pin `dir` as this process's cwd anchor through `VFS_PATH_CTL/SET_CWD`.
pub(crate) fn set_cwd(dir: Handle) -> Result<(), Errno> {
    let record = PathCtl::SetCwd { dir: dir.0 };
    let mut bytes = [0u8; 64];
    let length = record.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    checked(syscall6(
        raven_abi::syscall::VFS_PATH_CTL,
        raven_proto_fs::path_ctl::OP_SET_CWD as usize,
        bytes.as_ptr() as usize,
        length,
        0,
        0,
        0,
    ))
    .map(|_| ())
}

/// Create an owner-only mount control for `target`; returns its handle and boot-unique id.
pub(crate) fn mount_ctl_create(target: Handle, policy: u32) -> Result<(Handle, u64), Errno> {
    let mut id = [0u8; 8];
    let record = PathCtl::MountCtl {
        kind: if policy == 0 { 1 } else { 4 },
        target: target.0,
        mount: u64::from(policy),
        out: id.as_mut_ptr() as u64,
    };
    let mut bytes = [0u8; 64];
    let length = record.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    let value = checked(syscall6(
        raven_abi::syscall::VFS_PATH_CTL,
        OP_MOUNT_CTL as usize,
        bytes.as_ptr() as usize,
        length,
        0,
        0,
        0,
    ))?;
    let handle = Handle(u32::try_from(value).map_err(|_| Errno::EINVAL)?);
    Ok((handle, u64::from_le_bytes(id)))
}

/// Close a mount control if no live request is bound through it.
pub(crate) fn mount_ctl_close(mount: Handle) -> Result<(), Errno> {
    mount_ctl_op(2, mount)
}

/// Detach a mount control from fresh binds while held references continue.
pub(crate) fn mount_ctl_detach(mount: Handle) -> Result<(), Errno> {
    mount_ctl_op(3, mount)
}

fn mount_ctl_op(kind: u32, mount: Handle) -> Result<(), Errno> {
    let record = PathCtl::MountCtl {
        kind,
        target: 0,
        mount: u64::from(mount.0),
        out: 0,
    };
    let mut bytes = [0u8; 64];
    let length = record.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    checked(syscall6(
        raven_abi::syscall::VFS_PATH_CTL,
        OP_MOUNT_CTL as usize,
        bytes.as_ptr() as usize,
        length,
        0,
        0,
        0,
    ))
    .map(|_| ())
}

/// Record the exact provider OFD and node type for a live parent request.
pub(crate) fn bind_ofd(
    active_request: Handle,
    mount_ctl: Handle,
    target_file: Handle,
    node_type: u32,
) -> Result<(), Errno> {
    let record = PathCtl::BindOfd {
        active_request: active_request.0,
        mount_ctl: mount_ctl.0,
        target_file: target_file.0,
        node_type,
    };
    let mut bytes = [0u8; 64];
    let length = record.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    checked(syscall6(
        raven_abi::syscall::VFS_PATH_CTL,
        OP_BIND_OFD as usize,
        bytes.as_ptr() as usize,
        length,
        0,
        0,
        0,
    ))
    .map(|_| ())
}

/// Open a byte path through `VFS_PATH_CTL/OPEN_AT`.
pub(crate) fn open_at(dir: Handle, flags: u32, mode: u32, path: &[u8]) -> Result<Handle, Errno> {
    let record = PathCtl::OpenAt {
        dir: dir.0,
        flags,
        mode,
        len: u32::try_from(path.len()).map_err(|_| Errno::EINVAL)?,
        path: path.as_ptr() as u64,
    };
    let mut bytes = [0u8; 64];
    let length = record.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    let value = checked(syscall6(
        raven_abi::syscall::VFS_PATH_CTL,
        OP_OPEN_AT as usize,
        bytes.as_ptr() as usize,
        length,
        0,
        0,
        0,
    ))?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

/// Mint the exact client-visible OFD for a node this provider opened.
pub(crate) fn open_node(cookie: u64, flags: u32) -> Result<Handle, Errno> {
    let value = checked(syscall6(
        raven_abi::syscall::OPEN_NODE,
        usize::try_from(cookie).map_err(|_| Errno::EINVAL)?,
        flags as usize,
        0,
        0,
        0,
        0,
    ))?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

/// Open one captured provider byte path from a provider root handle.
pub(crate) fn open_bytes(
    target: Handle,
    path: &[u8],
    flags: u32,
    mode: u32,
) -> Result<Handle, Errno> {
    let value = checked(syscall6(
        raven_abi::syscall::OPEN_BYTES,
        target.0 as usize,
        path.as_ptr() as usize,
        path.len(),
        flags as usize,
        mode as usize,
        0,
    ))?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

/// Read the pinned cwd's absolute byte path into `buffer`; returns its length.
pub(crate) fn get_cwd(buffer: &mut [u8]) -> Result<usize, Errno> {
    let cap = u32::try_from(buffer.len()).map_err(|_| Errno::EINVAL)?;
    let record = PathCtl::GetCwd {
        cap,
        dst: buffer.as_mut_ptr() as u64,
    };
    let mut bytes = [0u8; 64];
    let length = record.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    checked(syscall6(
        raven_abi::syscall::VFS_PATH_CTL,
        OP_GET_CWD as usize,
        bytes.as_ptr() as usize,
        length,
        0,
        0,
        0,
    ))
}

pub(crate) fn recv(packet: &mut [u8]) -> Result<Handle, Errno> {
    let value = checked(syscall6(
        Syscall::RECV as usize,
        packet.as_mut_ptr() as usize,
        packet.len(),
        0,
        0,
        0,
        0,
    ))?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

pub(crate) fn send(request: Handle, packet: &[u8]) -> Result<(), Errno> {
    checked(syscall6(
        Syscall::SEND as usize,
        request.0 as usize,
        packet.as_ptr() as usize,
        packet.len(),
        0,
        0,
        0,
    ))
    .map(|_| ())
}
