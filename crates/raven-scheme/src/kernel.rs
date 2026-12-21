// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The syscall surface used by the server and client frameworks.
//!
//! [`RtKernel`] uses the real S11 syscalls. Host tests and downstream services use a fake
//! implementation of [`Kernel`] instead, so the server/client state machines are testable without
//! a running kernel.

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_ipc::protocol::{self, Attachment, MAX_ATTACHMENTS, Opcode, PACKET_SIZE, REPLY_HANDLE};

use crate::sys;

/// The kernel operations used by `raven-scheme`.
///
/// `read` and `write` take an offset because the filesystem protocol models positioned I/O. The
/// current S11 `READ`/`WRITE` syscalls do not carry it, so [`RtKernel`] ignores the offset and the
/// server advances its own cursor; a future kernel revision can use the packet field directly.
pub trait Kernel: Clone {
    /// Adopt an already selected request on this worker; no capture/read authority.
    fn trace_bind(&self, _request: Handle) -> Result<u64, Errno> {
        Ok(0)
    }
    /// Drop the exact local diagnostic binding without changing request success.
    fn trace_unbind(&self, _cookie: u64) -> Result<(), Errno> {
        Ok(())
    }
    /// Annotate a bound block device operation, without capturing any payload.
    fn trace_block(
        &self,
        _request: Handle,
        _phase: u8,
        _op: u32,
        _errno: u16,
    ) -> Result<(), Errno> {
        Ok(())
    }
    /// Register a scheme name owned by the calling process.
    fn scheme_register(&self, name: &str) -> Result<(), Errno> {
        let _ = name;
        Err(Errno::ENOSYS)
    }

    /// Register a scheme name and return the owned `SchemeServer` handle.
    ///
    /// The default keeps fake kernels source-compatible; the real kernel returns the handle the
    /// provider needs for `FILE_BACKING_CTL REGISTER`.
    fn scheme_register_handle(&self, name: &str) -> Result<Handle, Errno> {
        self.scheme_register(name)?;
        Ok(Handle::NONE)
    }

    /// Open a scheme path with S11 open flags.
    fn open(&self, path: &str, flags: u32) -> Result<Handle, Errno> {
        let _ = (path, flags);
        Err(Errno::ENOSYS)
    }

    /// Read from a scheme file. The offset is advisory for targets whose kernel carries it.
    fn read(&self, file: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        let _ = (file, offset, buffer);
        Err(Errno::ENOSYS)
    }

    /// Write to a scheme file. The offset is advisory for targets whose kernel carries it.
    fn write(&self, file: Handle, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        let _ = (file, offset, buffer);
        Err(Errno::ENOSYS)
    }

    /// Positional read at `offset`; the file cursor does not move (PG-22).
    fn pread(&self, file: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        let _ = (file, offset, buffer);
        Err(Errno::ENOSYS)
    }

    /// Positional write at `offset`; the file cursor does not move (PG-22).
    fn pwrite(&self, file: Handle, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        let _ = (file, offset, buffer);
        Err(Errno::ENOSYS)
    }

    /// Move the file cursor and return the new offset (PG-22).
    fn seek(&self, file: Handle, offset: i64, whence: u32) -> Result<u64, Errno> {
        let _ = (file, offset, whence);
        Err(Errno::ENOSYS)
    }

    /// Close a scheme file.
    fn close(&self, file: Handle) -> Result<(), Errno> {
        let _ = file;
        Err(Errno::ENOSYS)
    }

    /// Drop one server-table handle without a scheme `CLOSE` round trip.
    ///
    /// SEND attachment sources are generic objects (OFD, memobj or file grant); the default
    /// keeps fake kernels source-compatible.
    fn handle_close(&self, handle: Handle) -> Result<(), Errno> {
        self.close(handle)
    }

    /// Duplicate a scheme file with a rights mask.
    fn dup(&self, file: Handle, rights: u32) -> Result<Handle, Errno> {
        let _ = (file, rights);
        Err(Errno::ENOSYS)
    }

    /// Read the 64-byte `FSTAT` record into `out`.
    fn fstat(&self, file: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
        let _ = (file, out);
        Err(Errno::ENOSYS)
    }

    /// Send a typed `CALL` request and receive the response.
    fn call(&self, file: Handle, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
        let _ = (file, request, response);
        Err(Errno::ENOSYS)
    }

    /// Pin `dir` as this process's cwd anchor (`VFS_PATH_CTL/SET_CWD`).
    fn set_cwd(&self, dir: Handle) -> Result<(), Errno> {
        let _ = dir;
        Err(Errno::ENOSYS)
    }

    /// Send one ordinary `CALL` under the live parent request's stamp.
    fn forward_call(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        let _ = (parent, target, request, response);
        Err(Errno::ENOSYS)
    }

    /// Read the pinned cwd's absolute byte path into `buffer`; returns its length.
    fn get_cwd(&self, buffer: &mut [u8]) -> Result<usize, Errno> {
        let _ = buffer;
        Err(Errno::ENOSYS)
    }

    /// Open a byte path with `VFS_PATH_CTL/OPEN_AT`.
    ///
    /// `dir` is `Handle::NONE` for an absolute path in this cut; the directory-relative walk is
    /// staged. The kernel validates the bytes and captures the scheme suffix for the server.
    fn open_at(&self, dir: Handle, flags: u32, mode: u32, path: &[u8]) -> Result<Handle, Errno> {
        let _ = (dir, flags, mode, path);
        Err(Errno::ENOSYS)
    }

    /// Create an owner-only mount control for `target`; returns its handle and boot-unique id.
    fn mount_ctl_create(&self, target: Handle) -> Result<(Handle, u64), Errno> {
        let _ = target;
        Err(Errno::ENOSYS)
    }

    /// Create a mount control with explicit execution policy.
    fn mount_ctl_create_with_policy(
        &self,
        target: Handle,
        policy: u32,
    ) -> Result<(Handle, u64), Errno> {
        if policy != 0 {
            return Err(Errno::ENOSYS);
        }
        self.mount_ctl_create(target)
    }

    /// Close a mount control if no live request is bound through it.
    fn mount_ctl_close(&self, mount: Handle) -> Result<(), Errno> {
        let _ = mount;
        Err(Errno::ENOSYS)
    }

    /// Detach a mount control from fresh binds.
    fn mount_ctl_detach(&self, mount: Handle) -> Result<(), Errno> {
        let _ = mount;
        Err(Errno::ENOSYS)
    }

    /// Record the exact provider OFD and node type for a live parent request.
    fn bind_ofd(
        &self,
        active_request: Handle,
        mount_ctl: Handle,
        target_file: Handle,
        node_type: u32,
    ) -> Result<(), Errno> {
        let _ = (active_request, mount_ctl, target_file, node_type);
        Err(Errno::ENOSYS)
    }

    /// Open one captured provider byte path from a provider root handle.
    fn open_bytes(
        &self,
        target: Handle,
        path: &[u8],
        flags: u32,
        mode: u32,
    ) -> Result<Handle, Errno> {
        let _ = (target, path, flags, mode);
        Err(Errno::ENOSYS)
    }

    /// Mint the exact client-visible OFD for a node this provider opened (`OPEN_NODE`).
    fn open_node(&self, cookie: u64, flags: u32) -> Result<Handle, Errno> {
        let _ = (cookie, flags);
        Err(Errno::ENOSYS)
    }

    /// Send one provider-facing `FsNode` request under the live parent request's stamp.
    ///
    /// The kernel validates that the parent is a writable request this process serves and that
    /// it is still live, then submits opcode 12 to `target` with the parent's authenticated
    /// caller context. A kernel without the extension returns `ENOSYS`.
    fn fsnode(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        let _ = (parent, target, request, response);
        Err(Errno::ENOSYS)
    }

    /// Install a reduced duplicate of `source` in the scheme server behind `file`.
    ///
    /// Returns the destination-valid handle the server can use in a later request
    /// (for example a PCM ring attached with `SET_BUFFER`). The server receives
    /// `rights` intersected with the source rights; a kernel without the extension
    /// returns `ENOSYS`.
    fn transfer_to_server(
        &self,
        file: Handle,
        source: Handle,
        rights: u32,
    ) -> Result<Handle, Errno> {
        let _ = (file, source, rights);
        Err(Errno::ENOSYS)
    }

    /// Receive one request packet; returns the server-side request handle.
    fn recv(&self, packet: &mut [u8]) -> Result<Handle, Errno> {
        let _ = packet;
        Err(Errno::ENOSYS)
    }

    /// Receive with a timeout in milliseconds.
    ///
    /// The S11 `RECV` syscall is blocking and has no timeout argument. The default implementation
    /// therefore ignores `timeout_ms` and calls [`Kernel::recv`]; fake kernels honor the timeout for
    /// host tests. `u64::MAX` means "wait forever".
    fn recv_timeout(&self, packet: &mut [u8], timeout_ms: u64) -> Result<Option<Handle>, Errno> {
        let _ = timeout_ms;
        self.recv(packet).map(Some)
    }

    /// Send one response packet for a server-side request handle.
    fn send(&self, request: Handle, packet: &[u8]) -> Result<(), Errno> {
        let _ = (request, packet);
        Err(Errno::ENOSYS)
    }

    /// Send a reply with S25 handle attachments.
    ///
    /// `attachments` are handles in this server's table; the kernel validates
    /// `Rights::TRANSFER`, installs reduced duplicates in the client's table and
    /// writes `[handle, rights_mask]` pairs after the inline data.  A kernel
    /// that does not implement attachments accepts the empty slice (a normal
    /// [`Kernel::send`]) and returns `ENOSYS` for a non-empty one.
    fn send_attach(
        &self,
        request: Handle,
        packet: &[u8],
        attachments: &[Attachment],
    ) -> Result<(), Errno> {
        if attachments.is_empty() {
            self.send(request, packet)
        } else {
            let _ = (request, packet);
            Err(Errno::ENOSYS)
        }
    }
}

/// The real S11 syscall implementation.
#[derive(Clone, Copy, Debug, Default)]
pub struct RtKernel;

impl Kernel for RtKernel {
    fn trace_bind(&self, request: Handle) -> Result<u64, Errno> {
        sys::capture_annotation(sys::capture_abi::BIND, [request.0 as usize, 0, 0, 0, 0])
            .map(|cookie| cookie as u64)
    }
    fn trace_unbind(&self, cookie: u64) -> Result<(), Errno> {
        sys::capture_annotation(sys::capture_abi::UNBIND, [cookie as usize, 0, 0, 0, 0]).map(|_| ())
    }
    fn trace_block(&self, request: Handle, phase: u8, op: u32, errno: u16) -> Result<(), Errno> {
        sys::capture_annotation(
            sys::capture_abi::BLOCK_MARK,
            [
                request.0 as usize,
                usize::from(phase),
                op as usize,
                usize::from(errno),
                0,
            ],
        )
        .map(|_| ())
    }
    fn scheme_register(&self, name: &str) -> Result<(), Errno> {
        sys::scheme_register(name)
    }

    fn scheme_register_handle(&self, name: &str) -> Result<Handle, Errno> {
        sys::scheme_register_handle(name)
    }

    fn open(&self, path: &str, flags: u32) -> Result<Handle, Errno> {
        sys::open(path, flags)
    }

    fn read(&self, file: Handle, _offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        sys::read(file, buffer)
    }

    fn write(&self, file: Handle, _offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        sys::write(file, buffer)
    }

    fn pread(&self, file: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        sys::pread(file, offset, buffer)
    }

    fn pwrite(&self, file: Handle, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        sys::pwrite(file, offset, buffer)
    }

    fn seek(&self, file: Handle, offset: i64, whence: u32) -> Result<u64, Errno> {
        sys::seek(file, offset, whence)
    }

    fn close(&self, file: Handle) -> Result<(), Errno> {
        sys::close(file)
    }

    fn handle_close(&self, handle: Handle) -> Result<(), Errno> {
        sys::handle_close(handle)
    }

    fn dup(&self, file: Handle, rights: u32) -> Result<Handle, Errno> {
        sys::dup(file, rights)
    }

    fn fstat(&self, file: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
        sys::fstat(file, out)
    }

    fn call(&self, file: Handle, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
        sys::call(file, request, response)
    }

    fn fsnode(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        sys::fsnode(parent, target, request, response)
    }

    fn set_cwd(&self, dir: Handle) -> Result<(), Errno> {
        sys::set_cwd(dir)
    }

    fn open_at(&self, dir: Handle, flags: u32, mode: u32, path: &[u8]) -> Result<Handle, Errno> {
        sys::open_at(dir, flags, mode, path)
    }

    fn get_cwd(&self, buffer: &mut [u8]) -> Result<usize, Errno> {
        sys::get_cwd(buffer)
    }

    fn open_node(&self, cookie: u64, flags: u32) -> Result<Handle, Errno> {
        sys::open_node(cookie, flags)
    }

    fn open_bytes(
        &self,
        target: Handle,
        path: &[u8],
        flags: u32,
        mode: u32,
    ) -> Result<Handle, Errno> {
        sys::open_bytes(target, path, flags, mode)
    }

    fn forward_call(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        sys::forward_call(parent, target, request, response)
    }

    fn mount_ctl_create(&self, target: Handle) -> Result<(Handle, u64), Errno> {
        sys::mount_ctl_create(target, 0)
    }

    fn mount_ctl_create_with_policy(
        &self,
        target: Handle,
        policy: u32,
    ) -> Result<(Handle, u64), Errno> {
        sys::mount_ctl_create(target, policy)
    }

    fn mount_ctl_close(&self, mount: Handle) -> Result<(), Errno> {
        sys::mount_ctl_close(mount)
    }

    fn mount_ctl_detach(&self, mount: Handle) -> Result<(), Errno> {
        sys::mount_ctl_detach(mount)
    }

    fn bind_ofd(
        &self,
        active_request: Handle,
        mount_ctl: Handle,
        target_file: Handle,
        node_type: u32,
    ) -> Result<(), Errno> {
        sys::bind_ofd(active_request, mount_ctl, target_file, node_type)
    }

    fn transfer_to_server(
        &self,
        file: Handle,
        source: Handle,
        rights: u32,
    ) -> Result<Handle, Errno> {
        sys::handle_transfer_file(file, source, Rights(rights))
    }

    fn recv(&self, packet: &mut [u8]) -> Result<Handle, Errno> {
        sys::recv(packet)
    }

    fn send(&self, request: Handle, packet: &[u8]) -> Result<(), Errno> {
        sys::send(request, packet)
    }

    fn send_attach(
        &self,
        request: Handle,
        packet: &[u8],
        attachments: &[Attachment],
    ) -> Result<(), Errno> {
        if attachments.is_empty() {
            return sys::send(request, packet);
        }
        let bytes = apply_attachments(packet, attachments)?;
        sys::send(request, &bytes)
    }
}

/// Apply the S25 attachment layout to an encoded reply packet.
///
/// The rules are shared by [`RtKernel`] and the host `FakeKernel`, so tests see
/// the same packet a kernel would validate.
pub(crate) fn apply_attachments(
    packet: &[u8],
    attachments: &[Attachment],
) -> Result<[u8; PACKET_SIZE], Errno> {
    if attachments.len() > MAX_ATTACHMENTS || packet.len() != PACKET_SIZE {
        return Err(Errno::E2BIG);
    }
    let mut bytes = [0u8; PACKET_SIZE];
    bytes.copy_from_slice(packet);
    let mut decoded = protocol::decode(&bytes).map_err(|_| Errno::EPROTO)?;
    decoded.validate(true).map_err(|_| Errno::EPROTO)?;
    let opcode = Opcode::from_u16(decoded.opcode).ok_or(Errno::EPROTO)?;
    if opcode == Opcode::Open {
        if attachments.len() != 1 {
            return Err(Errno::E2BIG);
        }
        decoded.flags |= REPLY_HANDLE;
    } else if opcode == Opcode::Call {
        let pairs = u64::try_from(attachments.len())
            .map_err(|_| Errno::E2BIG)?
            .checked_mul(8)
            .ok_or(Errno::E2BIG)?;
        decoded.buffer_len = u64::from(decoded.data_len)
            .checked_add(pairs)
            .ok_or(Errno::E2BIG)?;
    } else if opcode == Opcode::FsNode {
        // The reported length covers the typed header and the installed pair, so copy-back
        // carries both; the kernel still places the pair after the header.
        if attachments.len() != 1 {
            return Err(Errno::E2BIG);
        }
        let pairs = u64::try_from(attachments.len())
            .map_err(|_| Errno::E2BIG)?
            .checked_mul(8)
            .ok_or(Errno::E2BIG)?;
        decoded.buffer_len = decoded.buffer_len.checked_add(pairs).ok_or(Errno::E2BIG)?;
    } else {
        return Err(Errno::E2BIG);
    }
    decoded.attach_count = u32::try_from(attachments.len()).map_err(|_| Errno::E2BIG)?;
    for (index, attachment) in attachments.iter().enumerate() {
        decoded.attach[index] = *attachment;
    }
    protocol::encode(&decoded, &mut bytes).map_err(|_| Errno::EPROTO)?;
    Ok(bytes)
}
