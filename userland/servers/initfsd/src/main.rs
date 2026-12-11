// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD read-only filesystem server over the initfs (`initfs:` scheme).

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use raven_abi::errno::Errno;
    use raven_abi::types::prot;
    use raven_initfsd::model::{FileEntry, Model, NodeRef};
    use raven_proto_fs::{
        ACCESS_EXEC, Call, CallRequest, CallResponse, DT_LNK, EXPECT_MISSING, FSNODE_FLAG_LINK,
        FSNODE_FLAG_OFD, FsNode, FsNodeReply, OpenFlags, S_IFDIR, S_IFLNK, S_IFMT, Stat, StatFs,
    };
    use raven_rt::entry;
    use raven_scheme::{Ctx, FsNodeOut, Handler, HandlerResult, OpenTable, Opened, Server};

    entry!(main);

    /// S11 `Opcode::Open` wire value.
    const OPEN_OPCODE: u16 = 1;
    /// Aggregate open-file-description budget.
    const MAX_OPEN_FILES: usize = 256;

    struct OpenState {
        node: NodeRef,
    }

    struct InitfsHandler {
        model: Model,
        opens: OpenTable<OpenState>,
        pending: Option<(u64, String)>,
    }

    impl InitfsHandler {
        fn node_header(response: &mut [u8], reply: FsNodeReply) -> HandlerResult<usize> {
            let mut header = [0u8; 64];
            let length = reply.encode(&mut header).map_err(|_| Errno::EPROTO)?;
            if response.len() < length {
                return Err(Errno::EINVAL.into());
            }
            response[..length].copy_from_slice(&header[..length]);
            Ok(length)
        }
    }

    impl Handler for InitfsHandler {
        fn fsnode_out(
            &mut self,
            request: &[u8],
            response: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<FsNodeOut> {
            const HEADER: usize = 36;
            let node = FsNode::decode(request).map_err(|_| Errno::EPROTO)?;
            if let FsNode::Child {
                dir_ref,
                need_link: true,
                name,
            } = node
            {
                let reply = self.model.fsnode_child(dir_ref, name)?;
                if reply.kind != u16::from(DT_LNK) {
                    let written = self.fsnode(request, response, ctx)?;
                    return Ok(FsNodeOut::plain(written));
                }
                let target = Model::node_from_reference(reply.reference)?;
                let capacity = response.len().saturating_sub(HEADER);
                let length = read_node(
                    &self.model,
                    target,
                    0,
                    &mut response[HEADER..HEADER + capacity],
                )?;
                let mut reply = reply;
                reply.flags |= FSNODE_FLAG_LINK;
                reply.length = u32::try_from(length).map_err(|_| Errno::EOVERFLOW)?;
                let mut header = [0u8; 64];
                let length = reply.encode(&mut header).map_err(|_| Errno::EPROTO)?;
                response[..length].copy_from_slice(&header[..length]);
                return Ok(FsNodeOut::plain(length + reply.length as usize));
            }
            if let FsNode::PathFinal {
                parent,
                expected,
                second,
                second_parent,
                root,
                name,
                second_name,
                request,
            } = node
            {
                // Read-only provider: only the single-operand lookup forms are served.
                if second != EXPECT_MISSING || second_parent != 0 || !second_name.is_empty() {
                    return Err(Errno::ENOSYS.into());
                }
                if root != 0 && !self.model.under_root(root, parent)? {
                    return Err(Errno::EACCES.into());
                }
                let parent_node = Model::node_from_reference(parent)?;
                let parent_stat = self.model.stat(parent_node)?;
                if !ctx.credentials.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_EXEC,
                ) {
                    return Err(Errno::EACCES.into());
                }
                let child = self.model.fsnode_child(parent, name)?;
                if expected != EXPECT_MISSING && expected != child.reference {
                    return Err(Errno::ESTALE.into());
                }
                let child_node = Model::node_from_reference(child.reference)?;
                let stat = self.model.stat(child_node)?;
                let decoded =
                    CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
                let nested = match decoded.call {
                    Call::Lstat { .. } => CallResponse::Stat { status: 0, stat },
                    Call::Readlink { .. } => {
                        if stat.mode & S_IFMT != S_IFLNK {
                            return Err(Errno::EINVAL.into());
                        }
                        let mut target = [0u8; 4096];
                        let length = read_node(&self.model, child_node, 0, &mut target)?;
                        let nested = CallResponse::Readlink {
                            status: 0,
                            target: &target[..length],
                        }
                        .encode(&mut response[HEADER..])
                        .map_err(|_| Errno::EPROTO)?;
                        let header = FsNodeReply {
                            kind: child.kind,
                            flags: 0,
                            reference: child.reference,
                            cookie: 0,
                            length: u32::try_from(nested)
                                .map_err(|_| Errno::EOVERFLOW)?,
                        };
                        let written = Self::node_header(response, header)?;
                        return Ok(FsNodeOut::plain(written + nested));
                    }
                    Call::Access { mode, .. } => {
                        let allowed = ctx.credentials.permitted_real(
                            (stat.mode & 0o7777) as u16,
                            stat.uid,
                            stat.gid,
                            mode as u16,
                        );
                        if allowed {
                            CallResponse::Status(0)
                        } else {
                            CallResponse::Status(-i32::from(Errno::EACCES.0))
                        }
                    }
                    _ => return Err(Errno::ENOSYS.into()),
                };
                let length = nested
                    .encode(&mut response[HEADER..])
                    .map_err(|_| Errno::EPROTO)?;
                let header = FsNodeReply {
                    kind: child.kind,
                    flags: 0,
                    reference: child.reference,
                    cookie: 0,
                    length: u32::try_from(length).map_err(|_| Errno::EOVERFLOW)?,
                };
                let written = Self::node_header(response, header)?;
                return Ok(FsNodeOut::plain(written + length));
            }
            let FsNode::OpenFinal {
                parent,
                expected,
                wire_flags,
                mode: _,
                requires_dir,
                name,
            } = node
            else {
                let written = self.fsnode(request, response, ctx)?;
                return Ok(FsNodeOut::plain(written));
            };
            if response.len() < HEADER {
                return Err(Errno::EINVAL.into());
            }
            let flags = OpenFlags::from_wire(wire_flags).map_err(|_| Errno::EINVAL)?;
            let (child, mut reply) = self.model.fsnode_open_final(
                parent,
                expected,
                flags,
                requires_dir,
                name,
            )?;
            if self.opens.len() >= MAX_OPEN_FILES {
                return Err(Errno::EMFILE.into());
            }
            let file_id = self.opens.insert(OpenState { node: child }, flags)?;
            let attach = match raven_scheme::Client::new()
                .open_node(file_id, u32::from(wire_flags) & 3)
            {
                Ok(handle) => handle,
                Err(error) => {
                    let _ = self.opens.close(file_id);
                    return Err(error.into());
                }
            };
            reply.flags = FSNODE_FLAG_OFD;
            let mut header = [0u8; 64];
            let length = reply.encode(&mut header).map_err(|_| Errno::EPROTO)?;
            if response.len() < length {
                let _ = self.opens.close(file_id);
                let _ = raven_scheme::Client::new().close(attach);
                return Err(Errno::EINVAL.into());
            }
            response[..length].copy_from_slice(&header[..length]);
            Ok(FsNodeOut {
                written: length,
                attach: Some(attach),
            })
        }

        fn fsnode(
            &mut self,
            request: &[u8],
            response: &mut [u8],
            _ctx: &Ctx,
        ) -> HandlerResult<usize> {
            const HEADER: usize = 36;
            if response.len() < HEADER {
                return Err(Errno::EINVAL.into());
            }
            let node = FsNode::decode(request).map_err(|_| Errno::EPROTO)?;
            let (reply, records) = match node {
                FsNode::Root { .. } => (self.model.fsnode_root(), 0),
                FsNode::Child { dir_ref, name, .. } => {
                    (self.model.fsnode_child(dir_ref, name)?, 0)
                }
                FsNode::Parent { dir_ref } => (self.model.fsnode_parent(dir_ref)?, 0),
                FsNode::DirRead {
                    dir_ref,
                    cookie,
                    cap,
                } => {
                    let capacity = usize::try_from(cap).map_err(|_| Errno::EINVAL)?;
                    let capacity = capacity.min(response.len() - HEADER);
                    let (written, next) = self.model.fsnode_dir_read(
                        dir_ref,
                        cookie,
                        &mut response[HEADER..HEADER + capacity],
                    )?;
                    (
                        FsNodeReply {
                            kind: u16::from(raven_proto_fs::DT_DIR),
                            flags: 0,
                            reference: self.model.fsnode_root().reference,
                            cookie: next,
                            length: u32::try_from(written).map_err(|_| Errno::EOVERFLOW)?,
                        },
                        written,
                    )
                }
                FsNode::OpenFinal { .. } | FsNode::PathFinal { .. } => {
                    return Err(Errno::ENOSYS.into());
                }
            };
            let mut header = [0u8; 64];
            let length = reply.encode(&mut header).map_err(|_| Errno::EPROTO)?;
            if response.len() < length + records {
                return Err(Errno::EINVAL.into());
            }
            response[..length].copy_from_slice(&header[..length]);
            Ok(length + records)
        }

        fn open_with(
            &mut self,
            path: &str,
            flags: OpenFlags,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            let Some((file_id, expected)) = self.pending.take() else {
                return Err(Errno::EINVAL.into());
            };
            if expected != path {
                return Err(Errno::EINVAL.into());
            }
            if flags.writable() || flags.create() {
                return Err(Errno::EROFS.into());
            }
            if !flags.readable() {
                return Err(Errno::EBADF.into());
            }
            if self.opens.len() >= MAX_OPEN_FILES {
                return Err(Errno::EMFILE.into());
            }
            let node = self.model.lookup(path)?;
            if flags.directory() && self.model.stat(node)?.mode & S_IFMT != S_IFDIR {
                return Err(Errno::ENOTDIR.into());
            }
            self.opens
                .insert_with_id(file_id, OpenState { node }, flags)?;
            Ok(Opened::File(file_id))
        }

        fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            if offset != 0 {
                return Err(Errno::EINVAL.into());
            }
            let Some(open) = self.opens.get_mut(file) else {
                return Err(Errno::EBADF.into());
            };
            let cursor = open.cursor();
            let read = read_node(&self.model, open.file.node, cursor, buffer)?;
            open.advance(read)?;
            Ok(read)
        }

        fn write(&mut self, _file: u64, _offset: u64, _buffer: &[u8]) -> HandlerResult<usize> {
            Err(Errno::EROFS.into())
        }

        fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            let node = self.opens.get(file).ok_or(Errno::EBADF)?.file.node;
            Ok(read_node(&self.model, node, offset, buffer)?)
        }

        fn pwrite(&mut self, _file: u64, _offset: u64, _buffer: &[u8]) -> HandlerResult<usize> {
            Err(Errno::EROFS.into())
        }

        fn seek(&mut self, file: u64, offset: i64, whence: u32) -> HandlerResult<u64> {
            let node = self.opens.get(file).ok_or(Errno::EBADF)?.file.node;
            let cursor = self.opens.get(file).ok_or(Errno::EBADF)?.cursor();
            let size = if whence == 2 {
                self.model.stat(node)?.size
            } else {
                0
            };
            let base = match whence {
                0 => 0,
                1 => cursor,
                2 => size,
                _ => return Err(Errno::EINVAL.into()),
            };
            let Some(new_offset) = seek_target(base, offset) else {
                return Err(Errno::EINVAL.into());
            };
            self.opens
                .get_mut(file)
                .ok_or(Errno::EBADF)?
                .set_cursor(new_offset);
            Ok(new_offset)
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            self.opens.close(file)?;
            Ok(())
        }

        fn dup(&mut self, file: u64) -> HandlerResult<u64> {
            Ok(self.opens.dup(file)?)
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            let node = self.opens.get(file).ok_or(Errno::EBADF)?.file.node;
            Ok(self.model.stat(node)?)
        }

        fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
            if self.opens.get(file).is_none() {
                return Err(Errno::EBADF.into());
            }
            let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
            match decoded.call {
                Call::Lstat { path } => {
                    let path = core::str::from_utf8(path).map_err(|_| Errno::EINVAL)?;
                    let node = self.model.lookup(path)?;
                    let stat = self.model.stat(node)?;
                    CallResponse::Stat { status: 0, stat }
                        .encode(response)
                        .map_err(|_| Errno::EPROTO.into())
                }
                Call::Statfs => {
                    let statfs: StatFs = self.model.statfs();
                    CallResponse::StatFs { status: 0, statfs }
                        .encode(response)
                        .map_err(|_| Errno::EPROTO.into())
                }
                _ => status(response, Errno::EROFS),
            }
        }
    }

    /// Read one node, mapping a file's verified subrange for the copy.
    ///
    /// The metadata mapping never covers payload bytes, so a file read maps exactly the entry's
    /// pages (the kernel refuses anything outside the boot witness), copies the requested range
    /// and unmaps them before returning.
    fn read_node(
        model: &Model,
        node: NodeRef,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, Errno> {
        match node {
            NodeRef::Dir(index) => model.readdir(index, offset, buffer),
            NodeRef::File(index) => {
                const PAGE: u64 = 4096;
                let Some(window) = model.read_window(index, offset, buffer.len())? else {
                    return Ok(0);
                };
                let absolute = usize::try_from(window.offset).map_err(|_| Errno::EINVAL)?;
                let page = absolute & !(PAGE as usize - 1);
                let delta = absolute - page;
                let length = delta.checked_add(window.len).ok_or(Errno::EIO)?;
                raven_rt::sys::with_initfs_subrange(page, length, prot::READ, |data| {
                    let source = data.get(delta..delta + window.len).ok_or(Errno::EIO)?;
                    let target = buffer.get_mut(..window.len).ok_or(Errno::EINVAL)?;
                    target.copy_from_slice(source);
                    Ok(window.len)
                })
                .map_err(|_| Errno::EIO)?
            }
        }
    }

    fn seek_target(base: u64, offset: i64) -> Option<u64> {
        let target = i128::from(base).checked_add(i128::from(offset))?;
        if target < 0 || target > u64::MAX as i128 {
            return None;
        }
        Some(target as u64)
    }

    fn status(response: &mut [u8], error: Errno) -> HandlerResult<usize> {
        CallResponse::Status(-(error.0 as i32))
            .encode(response)
            .map_err(|_| Errno::EPROTO.into())
    }

    fn main(args: raven_rt::Args) -> i32 {
        if let Some(value) = args.env_get("INITFS_HANDLE")
            && value != "1"
        {
            raven_rt::eprintln!("initfsd: INITFS_HANDLE must be 1, got {value}");
            return 1;
        }
        let initfs = match raven_rt::sys::map_initfs_metadata() {
            Ok(initfs) => initfs,
            Err(error) => {
                raven_rt::eprintln!("initfsd: initfs metadata map: {}", error.description());
                return 1;
            }
        };
        let entries: Vec<FileEntry<'static>> = initfs
            .entries_metadata()
            .map(|entry| FileEntry {
                path: entry.path,
                mode: entry.mode,
                mtime: entry.mtime,
                data_offset: entry.data_offset,
                data_len: entry.data_len,
            })
            .collect();
        let model = match Model::new(&entries) {
            Ok(model) => model,
            Err(_) => {
                raven_rt::eprintln!("initfsd: cannot build the path tree");
                return 1;
            }
        };
        let mut server = match Server::register("initfs") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::eprintln!("initfsd: {}", error.description());
                return 1;
            }
        };
        log_started("initfsd");
        let mut handler = InitfsHandler {
            model,
            opens: OpenTable::new(),
            pending: None,
        };
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            if packet.packet.opcode == OPEN_OPCODE
                && let Ok(path) = core::str::from_utf8(packet.packet.path_bytes())
            {
                handler.pending = Some((packet.packet.file_id, path.to_string()));
            }
            let _ = server.dispatch(packet, &mut handler);
        }
    }

    fn log_started(name: &str) {
        let client = raven_scheme::Client::new();
        let path = alloc::format!("log:{name}");
        if let Ok(handle) = client.open(&path, 2) {
            let _ = client.write(handle, 0, b"started\n");
            let _ = client.close(handle);
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
