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
    use raven_abi::types::{Handle, Rights, prot};
    use raven_initfsd::model::{FileEntry, Model, NodeRef};
    use raven_pager::managed::{
        FILE_FLUSH, FILE_PAGE_IN, FILE_PAGE_OUT, FILE_RELEASE, ManagedPacket,
    };
    use raven_proto_fs::{
        ACCESS_EXEC, Call, CallRequest, CallResponse, DT_LNK, EXPECT_MISSING, FILE_MAP_LEN,
        FSNODE_FLAG_LINK, FSNODE_FLAG_OFD, FileMapRequest, FsNode, FsNodeReply, OpenFlags,
        PROT_EXEC, PROT_MASK, PROT_READ, PROT_WRITE, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat,
        StatFs,
    };
    use raven_rt::entry;
    use raven_scheme::{
        CallReply, Ctx, FsNodeOut, Handler, HandlerResult, OpenTable, Opened, Server, provider,
    };

    entry!(main);

    /// S11 `Opcode::Open` wire value.
    const OPEN_OPCODE: u16 = 1;
    /// Aggregate open-file-description budget.
    const MAX_OPEN_FILES: usize = 256;
    /// Managed page size.
    const PAGE: u64 = 4096;

    struct OpenState {
        node: NodeRef,
    }

    struct InitfsHandler {
        model: Model,
        opens: OpenTable<OpenState>,
        pending: Option<(u64, String)>,
        /// Owner-only provider control from `FILE_BACKING_CTL REGISTER`.
        ctl: Handle,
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
                let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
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
                            length: u32::try_from(nested).map_err(|_| Errno::EOVERFLOW)?,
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
            let (child, mut reply) =
                self.model
                    .fsnode_open_final(parent, expected, flags, requires_dir, name)?;
            if flags.executable() {
                let stat = self.model.stat(child)?;
                if stat.mode & S_IFMT != S_IFREG
                    || !ctx
                        .credentials
                        .can_exec((stat.mode & 0o7777) as u16, stat.uid, stat.gid)
                {
                    return Err(Errno::EACCES.into());
                }
            }
            if self.opens.len() >= MAX_OPEN_FILES {
                return Err(Errno::EMFILE.into());
            }
            let file_id = self.opens.insert(OpenState { node: child }, flags)?;
            let attach = match raven_scheme::Client::new().open_node(file_id, flags.access_wire()) {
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
                FsNode::Child { dir_ref, name, .. } => (self.model.fsnode_child(dir_ref, name)?, 0),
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
            ctx: &Ctx,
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
            if !flags.readable() && !flags.executable() {
                return Err(Errno::EBADF.into());
            }
            if self.opens.len() >= MAX_OPEN_FILES {
                return Err(Errno::EMFILE.into());
            }
            let node = self.model.lookup(path)?;
            if flags.executable() {
                let stat = self.model.stat(node)?;
                if stat.mode & S_IFMT != S_IFREG
                    || !ctx
                        .credentials
                        .can_exec((stat.mode & 0o7777) as u16, stat.uid, stat.gid)
                {
                    return Err(Errno::EACCES.into());
                }
            }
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

        fn call_with(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<CallReply> {
            if file == 0 {
                if let Ok(packet) = ManagedPacket::decode(request) {
                    return self.managed(packet, ctx);
                }
                return Err(Errno::EBADF.into());
            }
            if request.len() == FILE_MAP_LEN
                && let Ok(map) = FileMapRequest::decode(request)
            {
                return self.map_grant(file, map);
            }
            let written = self.call(file, request, response)?;
            Ok(CallReply::new(written))
        }
    }

    impl InitfsHandler {
        /// Turn one client `OP_FILE_MAP` into a provider grant for the exact requested window.
        fn map_grant(&self, file: u64, map: FileMapRequest) -> HandlerResult<CallReply> {
            if self.ctl == Handle::NONE {
                return Err(Errno::ENOSYS.into());
            }
            if map.flags & !raven_proto_fs::MMAP_FLAGS_MASK != 0
                || map.prot == 0
                || map.prot & !PROT_MASK != 0
            {
                return Err(Errno::EINVAL.into());
            }
            let text = map.prot & PROT_EXEC != 0;
            if text && (map.shared() || map.prot & PROT_WRITE != 0) {
                return Err(Errno::EACCES.into());
            }
            let node = self.opens.get(file).ok_or(Errno::EBADF)?.file.node;
            let NodeRef::File(_) = node else {
                return Err(Errno::ENODEV.into());
            };
            if map.len == 0
                || !map.offset.is_multiple_of(PAGE)
                || !map.len.is_multiple_of(PAGE)
                || map.offset.checked_add(map.len).is_none()
            {
                return Err(Errno::EINVAL.into());
            }
            let stat = self.model.stat(node)?;
            if stat.mode & S_IFMT != S_IFREG {
                return Err(Errno::ENODEV.into());
            }
            let shared = map.shared();
            if shared && map.prot & PROT_WRITE != 0 {
                return Err(Errno::EACCES.into());
            }
            let max_prot = if text {
                map.prot
            } else if shared {
                PROT_READ
            } else {
                PROT_READ | PROT_WRITE
            };
            let (grant, _lease) = provider::grant(
                self.ctl, shared, stat.ino, 1, stat.size, map.offset, map.len, max_prot,
            )?;
            let mut rights = Rights::READ.union(Rights::MAP).union(Rights::TRANSFER);
            if text {
                rights = rights.union(Rights::EXEC);
            }
            if shared && map.prot & PROT_WRITE != 0 {
                rights = rights.union(Rights::WRITE);
            }
            let mut reply = CallReply::new(0);
            reply.attach(grant, rights.bits())?;
            Ok(reply)
        }

        /// Service one provider-owned page operation. Initfs is immutable and read-only.
        fn managed(&self, packet: ManagedPacket, ctx: &Ctx) -> HandlerResult<CallReply> {
            let Some(key) = packet.key() else {
                return Err(Errno::EINVAL.into());
            };
            // Model file inodes are the zero-based file index plus one.
            let index = key.ino.checked_sub(1).ok_or(Errno::EINVAL)?;
            let index = usize::try_from(index).map_err(|_| Errno::EINVAL)?;
            let node = NodeRef::File(index);
            match packet.op {
                FILE_PAGE_IN => {
                    let offset = packet.page.saturating_mul(PAGE);
                    let stat = self.model.stat(node)?;
                    if offset >= stat.size {
                        return Err(Errno::ENXIO.into());
                    }
                    let valid =
                        usize::try_from((stat.size - offset).min(PAGE)).map_err(|_| Errno::EIO)?;
                    let mut buffer = alloc::vec![0u8; valid];
                    let read = read_node(&self.model, node, offset, &mut buffer)?;
                    if read != valid {
                        return Err(Errno::EIO.into());
                    }
                    provider::page_bytes_in(ctx.request, packet.token, &buffer)?;
                    Ok(CallReply::new(0))
                }
                FILE_PAGE_OUT => Err(Errno::EROFS.into()),
                FILE_FLUSH | FILE_RELEASE => Ok(CallReply::new(0)),
                _ => Err(Errno::EINVAL.into()),
            }
        }
    }

    /// Read one node, mapping only the verified window this read needs.
    ///
    /// The metadata mapping never covers payload bytes. A file read maps the page-rounded outer
    /// interval that contains the requested bytes (the kernel refuses anything outside the boot
    /// witness), copies exactly the requested bytes at their displacement and unmaps the window
    /// before returning. A zero-length request or an offset at/past EOF maps nothing.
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
            raven_rt::console_eprintln!("initfsd: INITFS_HANDLE must be 1, got {value}");
            return 1;
        }
        let initfs = match raven_rt::sys::map_initfs_metadata() {
            Ok(initfs) => initfs,
            Err(error) => {
                raven_rt::console_eprintln!(
                    "initfsd: initfs metadata map: {}",
                    error.description()
                );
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
                raven_rt::console_eprintln!("initfsd: cannot build the path tree");
                return 1;
            }
        };
        let mut server = match Server::register("initfs") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("initfsd: {}", error.description());
                return 1;
            }
        };
        log_started("initfsd");
        let ctl = match raven_scheme::provider::register(server.provider_handle(), true) {
            Ok(ctl) => ctl,
            Err(error) => {
                raven_rt::console_eprintln!("initfsd: provider register: {}", error.description());
                return 1;
            }
        };
        let mut handler = InitfsHandler {
            model,
            opens: OpenTable::new(),
            pending: None,
            ctl,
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
