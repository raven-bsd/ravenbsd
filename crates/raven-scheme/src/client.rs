// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Client helpers over the S11 scheme syscalls.

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_proto_fs::{CallRequest, FSNODE_FLAG_OFD, FsNodeReply, OpenFlags, Stat};

use crate::kernel::{Kernel, RtKernel};

/// A typed client for one or more scheme files.
pub struct Client<K: Kernel = RtKernel> {
    kernel: K,
}

impl Client<RtKernel> {
    /// Create a client using the real syscall implementation.
    pub const fn new() -> Self {
        Self { kernel: RtKernel }
    }
}

impl Default for Client<RtKernel> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Kernel> Client<K> {
    /// Create a client over a caller-provided kernel implementation.
    pub const fn with_kernel(kernel: K) -> Self {
        Self { kernel }
    }

    /// Borrow the kernel implementation.
    pub const fn kernel(&self) -> &K {
        &self.kernel
    }

    /// Open a scheme path with raw S11 wire flags.
    ///
    /// This entry has no creation mode: a create through it uses the documented `0666` default.
    /// Callers that have a requested mode send it with the `OPEN` syscall instead.
    /// Prefer [`Client::open_flags`] with a validated [`OpenFlags`] value.
    pub fn open(&self, path: &str, flags: u32) -> Result<Handle, Errno> {
        self.kernel.open(path, flags)
    }

    /// Open a scheme path with validated K66 open flags.
    pub fn open_flags(&self, path: &str, flags: OpenFlags) -> Result<Handle, Errno> {
        self.kernel.open(path, u32::from(flags.to_wire()))
    }

    /// Read from `file` at `offset`.
    pub fn read(&self, file: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        self.kernel.read(file, offset, buffer)
    }

    /// Write to `file` at `offset`.
    pub fn write(&self, file: Handle, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        self.kernel.write(file, offset, buffer)
    }

    /// Positional read at `offset`; the file cursor does not move (PG-22).
    pub fn pread(&self, file: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        self.kernel.pread(file, offset, buffer)
    }

    /// Positional write at `offset`; the file cursor does not move (PG-22).
    pub fn pwrite(&self, file: Handle, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        self.kernel.pwrite(file, offset, buffer)
    }

    /// Move the file cursor and return the new offset (PG-22).
    pub fn seek(&self, file: Handle, offset: i64, whence: u32) -> Result<u64, Errno> {
        self.kernel.seek(file, offset, whence)
    }

    /// Close `file`.
    pub fn close(&self, file: Handle) -> Result<(), Errno> {
        self.kernel.close(file)
    }

    /// Duplicate `file` with a rights mask.
    pub fn dup(&self, file: Handle, rights: u32) -> Result<Handle, Errno> {
        self.kernel.dup(file, rights)
    }

    /// Read the `FSTAT` record for `file`.
    pub fn fstat(&self, file: Handle) -> Result<Stat, Errno> {
        let mut data = [0u8; 64];
        self.kernel.fstat(file, &mut data)?;
        Stat::decode(&data).map_err(|_| Errno::EPROTO)
    }

    /// Send a typed `CALL` request.
    pub fn call(&self, file: Handle, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
        self.kernel.call(file, request, response)
    }

    /// Open one captured provider byte path from a provider root handle.
    pub fn open_bytes(
        &self,
        target: Handle,
        path: &[u8],
        flags: u32,
        mode: u32,
    ) -> Result<Handle, Errno> {
        self.kernel.open_bytes(target, path, flags, mode)
    }

    /// Mint the exact client-visible OFD for a node this provider opened (`OPEN_NODE`).
    pub fn open_node(&self, cookie: u64, flags: u32) -> Result<Handle, Errno> {
        self.kernel.open_node(cookie, flags)
    }

    /// Send an `FsNode` request and return the typed reply length plus any attached OFD.
    ///
    /// The kernel writes the installed `[handle, rights]` pair immediately after the typed
    /// header when the provider sets `FSNODE_FLAG_OFD`; the handle is already in this process's
    /// table and can be passed to `BIND_OFD`.
    pub fn fsnode_out(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<(usize, Option<Handle>), Errno> {
        let total = self.fsnode(parent, target, request, response)?;
        const HEADER: usize = 36;
        if total < HEADER || total > response.len() {
            return Err(Errno::EPROTO);
        }
        let reply = FsNodeReply::decode(&response[..HEADER]).map_err(|_| Errno::EPROTO)?;
        if reply.flags & FSNODE_FLAG_OFD == 0 {
            return Ok((HEADER, None));
        }
        let start = total.checked_sub(8).ok_or(Errno::EPROTO)?;
        let pair = response.get(start..total).ok_or(Errno::EPROTO)?;
        let handle = u32::from_le_bytes(pair[..4].try_into().map_err(|_| Errno::EPROTO)?);
        Ok((HEADER, Some(Handle(handle))))
    }

    /// Send one provider-facing `FsNode` request under the live parent request's stamp.
    ///
    /// `parent` is the server-side request this process is serving; `target` is its authorized
    /// provider. The kernel rejects a stale, foreign or non-writable parent before submission.
    pub fn fsnode(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        self.kernel.fsnode(parent, target, request, response)
    }

    /// Pin `dir` as this process's cwd anchor through `VFS_PATH_CTL/SET_CWD`.
    ///
    /// The kernel keeps the handle alive and closes the previous anchor; a forked child inherits
    /// the anchors and process teardown releases them.
    pub fn set_cwd(&self, dir: Handle) -> Result<(), Errno> {
        self.kernel.set_cwd(dir)
    }

    /// Send one ordinary `CALL` under the live parent request's stamp.
    pub fn forward_call(
        &self,
        parent: Handle,
        target: Handle,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        self.kernel.forward_call(parent, target, request, response)
    }

    /// Read the pinned cwd's absolute byte path into `buffer`; returns its length.
    pub fn get_cwd(&self, buffer: &mut [u8]) -> Result<usize, Errno> {
        self.kernel.get_cwd(buffer)
    }

    /// Open a byte path through `VFS_PATH_CTL/OPEN_AT`.
    ///
    /// `dir` is `Handle::NONE` for an absolute path in this cut. The path bytes may contain
    /// components longer than the 256-byte inline OPEN field; the kernel delivers them as a
    /// captured request buffer.
    pub fn open_at(
        &self,
        dir: Handle,
        flags: u32,
        mode: u32,
        path: &[u8],
    ) -> Result<Handle, Errno> {
        self.kernel.open_at(dir, flags, mode, path)
    }

    /// Create an owner-only mount control for `target`; returns its handle and boot-unique id.
    pub fn mount_ctl_create(&self, target: Handle) -> Result<(Handle, u64), Errno> {
        self.kernel.mount_ctl_create(target)
    }

    /// Create an owner-only mount control with explicit execution policy.
    pub fn mount_ctl_create_with_policy(
        &self,
        target: Handle,
        policy: u32,
    ) -> Result<(Handle, u64), Errno> {
        self.kernel.mount_ctl_create_with_policy(target, policy)
    }

    /// Close a mount control if no live request is bound through it.
    pub fn mount_ctl_close(&self, mount: Handle) -> Result<(), Errno> {
        self.kernel.mount_ctl_close(mount)
    }

    /// Detach a mount control from fresh binds.
    pub fn mount_ctl_detach(&self, mount: Handle) -> Result<(), Errno> {
        self.kernel.mount_ctl_detach(mount)
    }

    /// Record the exact provider OFD and node type for a live parent request.
    pub fn bind_ofd(
        &self,
        active_request: Handle,
        mount_ctl: Handle,
        target_file: Handle,
        node_type: u32,
    ) -> Result<(), Errno> {
        self.kernel
            .bind_ofd(active_request, mount_ctl, target_file, node_type)
    }

    /// Install a reduced duplicate of `source` in the scheme server behind `file`.
    ///
    /// The returned handle is valid in the server's table, not the caller's.
    pub fn transfer_to_server(
        &self,
        file: Handle,
        source: Handle,
        rights: u32,
    ) -> Result<Handle, Errno> {
        self.kernel.transfer_to_server(file, source, rights)
    }

    /// Encode and send a [`CallRequest`].
    pub fn call_typed(
        &self,
        file: Handle,
        request: &CallRequest<'_>,
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        let mut bytes = [0u8; 640];
        let length = request.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
        self.call(file, &bytes[..length], response)
    }
}
