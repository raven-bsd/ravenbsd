// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Stateful `ramfs:` handler.
//!
//! This module is deliberately independent of the target runtime: the caller
//! supplies the clock, so the server logic can run under `cargo test` with a
//! fake kernel.  The real `main` in `main.rs` starts it with the syscall clock.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_pager::managed::{FILE_FLUSH, FILE_PAGE_IN, FILE_PAGE_OUT, FILE_RELEASE, ManagedPacket};
use raven_proto_fs::{
    ACCESS_EXEC, ACCESS_READ, ACCESS_WRITE, Call, CallRequest, CallResponse, Credentials, DT_BLK,
    DT_CHR, DT_DIR, DT_FIFO, DT_LNK, DT_REG, DT_SOCK, EXPECT_MISSING, FILE_MAP_LEN,
    FSNODE_FLAG_LINK, FSNODE_FLAG_OFD, FileMapRequest, FsNode, FsNodeReply, OpenFlags, PROT_EXEC,
    PROT_MASK, PROT_READ, PROT_WRITE, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG,
    S_IFSOCK, SetTime, Stat, StatFs, StatVfs,
};
use raven_ramfs_core::{Limits, ROOT_INO, Ramfs, SpecialKind};
use raven_scheme::{
    CallReply, Ctx, FsNodeOut, Handler, HandlerError, HandlerResult, OpenTable, Opened, provider,
};

use crate::fifo::{FifoBackend, Fifos, NoFifo};

/// Aggregate open-file-description budget.
///
/// The caller's `RLIMIT_NOFILE` soft limit is the per-process bound; this aggregate budget must
/// not be lower than the maximum any process may set. The kernel handle table is 65,536
/// (`raven-handles::MAX_HANDLES`), the same shape as FreeBSD `maxfilesperproc`, NetBSD
/// `maxfiles` and Linux `sysctl_nr_open`; the old 256 constant refused valid opens before the
/// caller's limit.
pub const MAX_OPEN_FILES: usize = 65_536;

/// Managed page size.
const PAGE: u64 = 4096;

// Existing V1 OFD-status extension used by libc and the UFS provider.
const OP_SET_APPEND: u16 = 26;
const OP_GET_APPEND: u16 = 27;

fn raw_append_op(request: &[u8]) -> Option<u16> {
    if request.len() != raven_proto_fs::CALL_HEADER_LEN
        || u16::from_le_bytes([request[0], request[1]]) != raven_proto_fs::VERSION
    {
        return None;
    }
    let op = u16::from_le_bytes([request[2], request[3]]);
    matches!(op, OP_SET_APPEND | OP_GET_APPEND).then_some(op)
}

fn head(bytes: &[u8]) -> [u8; 8] {
    let mut prefix = [0u8; 8];
    let length = bytes.len().min(prefix.len());
    prefix[..length].copy_from_slice(&bytes[..length]);
    prefix
}

/// One open-file description's server state.
struct OpenState {
    ino: u64,
    writer: bool,
    dir_generation: Option<u32>,
    /// Mutable OFD status, distinct from initial-open validation/access rights.
    append: bool,
}

/// Count open descriptions separately from handles; text grants exclude writers.
#[derive(Default)]
struct InodePins {
    total: u32,
    writers: u32,
}

/// Mint the exact client-visible OFD for a provider node (`OPEN_NODE`).
pub type NodeMint = fn(u64, u32) -> Result<Handle, Errno>;

fn sys_node_mint(cookie: u64, flags: u32) -> Result<Handle, Errno> {
    raven_scheme::Client::new().open_node(cookie, flags)
}

/// The ramfs server handler.
pub struct RamfsHandler<B: FifoBackend = NoFifo> {
    fs: Ramfs,
    opens: OpenTable<OpenState>,
    refs: BTreeMap<u64, InodePins>,
    /// Live managed backings mapped to their pinned inode.
    backings: BTreeMap<u64, u64>,
    /// Current backing id and published sequence for each live inode.
    lease: BTreeMap<u64, (u64, u64)>,
    dir_generations: BTreeMap<u64, u32>,
    pending: Option<(u64, String)>,
    fifos: Fifos<B>,
    now: fn() -> i64,
    trace: bool,
    /// `OPEN_NODE` binding; tests replace it with a fake.
    mint: NodeMint,
    /// Owner-only provider control from `FILE_BACKING_CTL REGISTER`; `NONE` in host tests.
    ctl: Handle,
}

impl RamfsHandler<NoFifo> {
    #[cfg(test)]
    /// Create a handler over a fresh ramfs.
    pub fn new(now: fn() -> i64) -> Self {
        Self::with_trace(now, false)
    }

    #[cfg(test)]
    /// Create a handler with an explicit root directory mode.
    pub fn with_root_mode(now: fn() -> i64, root_mode: u16) -> Self {
        Self::with_trace_root_mode(now, false, root_mode)
    }

    #[cfg(test)]
    /// Create a handler with the optional request trace enabled.
    pub fn with_trace(now: fn() -> i64, trace: bool) -> Self {
        Self::with_trace_root_mode(now, trace, 0o755)
    }

    #[cfg(test)]
    /// Create a handler with an explicit root mode and optional request trace.
    pub fn with_trace_root_mode(now: fn() -> i64, trace: bool, root_mode: u16) -> Self {
        Self::with_backend(now, trace, root_mode, NoFifo)
    }
}

impl<B: FifoBackend> RamfsHandler<B> {
    /// Create a handler with a FIFO pipe backend.
    pub fn with_backend(now: fn() -> i64, trace: bool, root_mode: u16, backend: B) -> Self {
        Self {
            fs: Ramfs::with_root_mode(Limits::default(), now(), root_mode),
            opens: OpenTable::new(),
            refs: BTreeMap::new(),
            backings: BTreeMap::new(),
            lease: BTreeMap::new(),
            dir_generations: BTreeMap::new(),
            pending: None,
            fifos: Fifos::new(backend),
            now,
            trace,
            mint: sys_node_mint,
            ctl: Handle::NONE,
        }
    }

    /// Attach the provider control returned by `FILE_BACKING_CTL REGISTER`.
    #[cfg(target_os = "none")]
    pub fn set_provider_ctl(&mut self, ctl: Handle) {
        self.ctl = ctl;
    }

    fn trace(&self, args: core::fmt::Arguments<'_>) {
        if !self.trace {
            return;
        }
        #[cfg(target_os = "none")]
        raven_rt::console_println!("{args}");
        #[cfg(not(target_os = "none"))]
        let _ = args;
    }

    /// Record the kernel file id and path of the next `OPEN`.
    ///
    /// `raven-scheme` does not pass the kernel file id to the handler, so the
    /// server loop and host tests set this before dispatch.
    pub fn expect_open(&mut self, file_id: u64, path: &str) {
        self.pending = Some((file_id, path.to_string()));
    }

    fn clock(&self) -> i64 {
        (self.now)()
    }

    fn reference(&mut self, ino: u64, writer: bool) -> Result<(), Errno> {
        let pins = self.refs.entry(ino).or_default();
        pins.total = pins.total.checked_add(1).ok_or(Errno::EMFILE)?;
        pins.writers += u32::from(writer);
        Ok(())
    }

    fn check_write(&self, ino: u64) -> Result<(), Errno> {
        if let Some(&(backing, _)) = self.lease.get(&ino) {
            provider::check_write(self.ctl, backing)?;
        }
        Ok(())
    }

    fn dereference(&mut self, ino: u64, writer: bool) {
        let Some(pins) = self.refs.get_mut(&ino) else {
            return;
        };
        pins.writers -= u32::from(writer);
        if pins.total > 1 {
            pins.total -= 1;
            return;
        }
        self.refs.remove(&ino);
        self.release_if_unreferenced(ino);
    }

    fn release_if_unreferenced(&mut self, ino: u64) {
        if !self.refs.contains_key(&ino) && self.fs.is_unlinked(ino) {
            self.fifos.release(ino);
            self.dir_generations.remove(&ino);
            let _ = self.fs.release(ino);
        }
    }

    fn bump_dir(&mut self, ino: u64) {
        let generation = self.dir_generations.entry(ino).or_insert(0);
        *generation = generation.wrapping_add(1).max(1);
    }

    fn parent_ino(&self, dir_ino: u64, path: &str) -> Result<u64, Errno> {
        let trimmed = path.trim_end_matches('/');
        let (base, parent) = if let Some(rest) = trimmed.strip_prefix('/') {
            (ROOT_INO, rest.rsplit_once('/').map(|(parent, _)| parent))
        } else if dir_ino == ROOT_INO {
            (ROOT_INO, trimmed.rsplit_once('/').map(|(parent, _)| parent))
        } else {
            (dir_ino, trimmed.rsplit_once('/').map(|(parent, _)| parent))
        };
        match parent {
            Some(parent) if !parent.is_empty() => self.fs.lookup_at(base, parent),
            _ => Ok(base),
        }
    }

    fn open_ino(
        &mut self,
        path: &str,
        flags: OpenFlags,
        mode: u32,
        creds: &Credentials,
    ) -> Result<(u64, bool), Errno> {
        let now = self.clock();
        let existing = if flags.nofollow() {
            self.fs.lookup_no_follow_at_checked(ROOT_INO, path, creds)
        } else {
            self.fs.lookup_at_checked(ROOT_INO, path, creds)
        };
        let (ino, created) = match existing {
            Ok(ino) => {
                if flags.create() && flags.exclusive() {
                    return Err(Errno::EEXIST);
                }
                if flags.nofollow() && self.fs.stat(ino)?.mode & S_IFMT == S_IFLNK {
                    return Err(Errno::ELOOP);
                }
                (ino, false)
            }
            Err(Errno::ENOENT) if flags.create() => {
                let (_, _, parent) = self.fs.parent_and_name_checked(ROOT_INO, path, creds)?;
                if !creds.permitted(
                    (parent.mode & 0o7777) as u16,
                    parent.uid,
                    parent.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Err(Errno::EACCES);
                }
                let mode = u16::try_from(mode & 0o7777).map_err(|_| Errno::EINVAL)?;
                (
                    self.fs
                        .create_file_at_owned(ROOT_INO, path, mode, creds.euid, creds.egid, now)?,
                    true,
                )
            }
            Err(error) => return Err(error),
        };
        let stat = self.fs.stat(ino)?;
        let is_dir = stat.mode & S_IFMT == S_IFDIR;
        if flags.executable()
            && (stat.mode & S_IFMT != S_IFREG
                || !creds.can_exec((stat.mode & 0o7777) as u16, stat.uid, stat.gid))
        {
            return Err(Errno::EACCES);
        }
        if flags.directory() && !is_dir {
            return Err(Errno::ENOTDIR);
        }
        if is_dir && flags.writable() {
            return Err(Errno::EISDIR);
        }
        let mut want = 0;
        if flags.readable() {
            want |= ACCESS_READ;
        }
        if flags.writable() || flags.truncate() {
            want |= ACCESS_WRITE;
        }
        if want != 0 && !creds.permitted((stat.mode & 0o7777) as u16, stat.uid, stat.gid, want) {
            return Err(Errno::EACCES);
        }
        if flags.writable() || flags.truncate() {
            self.check_write(ino)?;
        }
        if flags.truncate() {
            if is_dir {
                return Err(Errno::EISDIR);
            }
            self.truncate_with_backing(ino, 0, now)?;
        }
        Ok((ino, created))
    }

    fn status(response: &mut [u8], result: Result<(), Errno>) -> HandlerResult<usize> {
        let status = match result {
            Ok(()) => 0,
            Err(error) => -(error.0 as i32),
        };
        CallResponse::Status(status)
            .encode(response)
            .map_err(|_| Errno::EPROTO.into())
    }

    fn status_with_ino(
        response: &mut [u8],
        result: Result<u64, Errno>,
        handler: &mut RamfsHandler<B>,
    ) -> HandlerResult<usize> {
        match result {
            Ok(ino) => {
                handler.release_if_unreferenced(ino);
                Self::status(response, Ok(()))
            }
            Err(error) => Self::status(response, Err(error)),
        }
    }
}

fn dt(mode: u32) -> u16 {
    match mode & S_IFMT {
        S_IFDIR => u16::from(DT_DIR),
        S_IFLNK => u16::from(DT_LNK),
        S_IFIFO => u16::from(DT_FIFO),
        S_IFCHR => u16::from(DT_CHR),
        S_IFBLK => u16::from(DT_BLK),
        S_IFSOCK => u16::from(DT_SOCK),
        _ => u16::from(DT_REG),
    }
}

impl<B: FifoBackend> RamfsHandler<B> {
    /// Write one `FsNodeReply` header into the captured response.
    fn node_header(response: &mut [u8], reply: FsNodeReply) -> HandlerResult<usize> {
        let mut header = [0u8; 64];
        let length = reply.encode(&mut header).map_err(|_| Errno::EPROTO)?;
        if response.len() < length {
            return Err(Errno::EINVAL.into());
        }
        response[..length].copy_from_slice(&header[..length]);
        Ok(length)
    }

    /// Resolve and admit the final entry of `OPEN_FINAL` under a pinned parent.
    #[allow(clippy::too_many_arguments)] // The OPEN sidecar carries the parent, flags and mode.
    fn open_final_node(
        &mut self,
        parent: u64,
        expected: u64,
        flags: OpenFlags,
        mode: u32,
        requires_dir: bool,
        name: &[u8],
        creds: &Credentials,
    ) -> Result<(u64, u16, Handle), Errno> {
        if self.opens.len() >= MAX_OPEN_FILES {
            return Err(Errno::EMFILE);
        }
        let now = self.clock();
        let existing = self
            .fs
            .lookup_no_follow_at_checked_bytes(parent, name, creds);
        let (ino, created) = match existing {
            Ok(ino) => {
                if expected != EXPECT_MISSING && expected != ino {
                    return Err(Errno::ESTALE);
                }
                if flags.create() && flags.exclusive() {
                    return Err(Errno::EEXIST);
                }
                let stat = self.fs.stat(ino)?;
                let file_type = stat.mode & S_IFMT;
                if flags.executable()
                    && (file_type != S_IFREG
                        || !creds.can_exec((stat.mode & 0o7777) as u16, stat.uid, stat.gid))
                {
                    return Err(Errno::EACCES);
                }
                if flags.nofollow() && file_type == S_IFLNK {
                    return Err(Errno::ELOOP);
                }
                if requires_dir && file_type != S_IFDIR {
                    return Err(Errno::ENOTDIR);
                }
                if file_type == S_IFDIR && flags.writable() {
                    return Err(Errno::EISDIR);
                }
                if matches!(file_type, S_IFIFO | S_IFCHR | S_IFBLK | S_IFSOCK) {
                    // FIFO/device attachments keep the legacy open path.
                    return Err(Errno::ENOSYS);
                }
                let mut want = 0;
                if flags.readable() {
                    want |= ACCESS_READ;
                }
                if flags.writable() || flags.truncate() {
                    want |= ACCESS_WRITE;
                }
                if want != 0
                    && !creds.permitted((stat.mode & 0o7777) as u16, stat.uid, stat.gid, want)
                {
                    return Err(Errno::EACCES);
                }
                if flags.writable() || flags.truncate() {
                    self.check_write(ino)?;
                }
                if flags.truncate() {
                    if file_type == S_IFDIR {
                        return Err(Errno::EISDIR);
                    }
                    self.truncate_with_backing(ino, 0, now)?;
                }
                (ino, false)
            }
            Err(Errno::ENOENT) if flags.create() => {
                if expected != EXPECT_MISSING {
                    return Err(Errno::ESTALE);
                }
                let parent_stat = self.fs.stat(parent)?;
                if parent_stat.mode & S_IFMT != S_IFDIR {
                    return Err(Errno::ENOTDIR);
                }
                if !creds.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Err(Errno::EACCES);
                }
                let mode = u16::try_from(
                    raven_abi::types::umask::open_create_mode(mode, creds.umask) & 0o7777,
                )
                .map_err(|_| Errno::EINVAL)?;
                let ino = self
                    .fs
                    .create_file_at_owned_bytes(parent, name, mode, creds.euid, creds.egid, now)?;
                (ino, true)
            }
            Err(error) => {
                return Err(error);
            }
        };
        if created {
            self.bump_dir(parent);
        }
        let stat = self.fs.stat(ino)?;
        let kind = dt(stat.mode);
        // A minted OFD has the same lifetime as a path OPEN. Its last
        // CLOSE must drop exactly one reference, including after unlink.
        let opened = (|| {
            let file_id = self.opens.insert(
                OpenState {
                    ino,
                    writer: flags.writable(),
                    dir_generation: None,
                    append: flags.append(),
                },
                flags,
            )?;
            if let Err(error) = self.reference(ino, flags.writable()) {
                let _ = self.opens.close(file_id);
                return Err(error);
            }
            let access = flags.access_wire();
            (self.mint)(file_id, access).inspect_err(|_| {
                let _ = self.opens.close(file_id);
                self.dereference(ino, flags.writable());
            })
        })();
        if opened.is_err() && created {
            let _ = self.fs.unlink_named(parent, name, now);
            self.release_if_unreferenced(ino);
        }
        Ok((ino, kind, opened?))
    }
}

impl<B: FifoBackend> RamfsHandler<B> {
    /// Whether `node` descends from `root` in the provider parent chain.
    fn under_root(&mut self, root: u64, node: u64) -> Result<bool, Errno> {
        let mut current = node;
        for _ in 0..4096 {
            if current == root {
                return Ok(true);
            }
            let parent = self.fs.parent_of(current)?;
            if parent == current {
                return Ok(false);
            }
            current = parent;
        }
        Err(Errno::ELOOP)
    }

    /// Whether the caller has `want` on the pinned parent directory.
    fn parent_perm(&mut self, parent: u64, creds: &Credentials, want: u16) -> Result<bool, Errno> {
        let stat = self.fs.stat(parent)?;
        Ok(creds.permitted((stat.mode & 0o7777) as u16, stat.uid, stat.gid, want))
    }
}

impl<B: FifoBackend> RamfsHandler<B> {
    /// Copy resident backing bytes first, then raw-read the uncovered gaps.
    fn read_with_resident(
        &mut self,
        ino: u64,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, Errno> {
        let Some((backing, seq)) = self.lease.get(&ino).copied() else {
            return self.fs.read(ino, offset, buffer, self.clock());
        };
        let end = offset.saturating_add(buffer.len() as u64);
        let mut done = 0usize;
        let mut pos = offset;
        while done < buffer.len() {
            let mut next = 0u64;
            let target = buffer.get_mut(done..).ok_or(Errno::EINVAL)?;
            let copied = match provider::read_resident(
                self.ctl, false, backing, seq, pos, target, &mut next,
            ) {
                Err(Errno::ENOENT) => {
                    // The retired backing still pins the inode until RELEASE.
                    self.lease.remove(&ino);
                    return self
                        .fs
                        .read(ino, pos, target, self.clock())
                        .map(|n| done + n);
                }
                result => result?,
            };
            done = done.saturating_add(copied);
            if done >= buffer.len() {
                break;
            }
            pos = pos.saturating_add(copied as u64);
            let boundary = next.clamp(pos, end);
            if boundary > pos {
                let want =
                    usize::try_from(boundary.saturating_sub(pos)).map_err(|_| Errno::EINVAL)?;
                let slice = buffer
                    .get_mut(done..done.saturating_add(want))
                    .ok_or(Errno::EINVAL)?;
                let read = self.fs.read(ino, pos, slice, self.clock())?;
                done = done.saturating_add(read);
                pos = pos.saturating_add(read as u64);
                if read < want {
                    break;
                }
            } else {
                let slice = buffer.get_mut(done..).ok_or(Errno::EINVAL)?;
                let read = self.fs.read(ino, pos, slice, self.clock())?;
                done = done.saturating_add(read);
                break;
            }
        }
        Ok(done)
    }

    /// Route an ordinary write through the live backing transaction when one exists.
    fn write_with_backing(&mut self, ino: u64, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        let Some((backing, seq)) = self.lease.get(&ino).copied() else {
            return self.fs.write(ino, offset, buffer, self.clock());
        };
        let end = offset
            .checked_add(u64::try_from(buffer.len()).map_err(|_| Errno::EOVERFLOW)?)
            .ok_or(Errno::EOVERFLOW)?;
        let token = match provider::begin(
            self.ctl,
            provider::TX_WRITE,
            backing,
            seq,
            offset,
            end,
            buffer,
        ) {
            Err(Errno::ENOENT) => {
                self.lease.remove(&ino);
                return self.fs.write(ino, offset, buffer, self.clock());
            }
            result => result?,
        };
        match self.fs.write(ino, offset, buffer, self.clock()) {
            Ok(written) => {
                let size = self.fs.stat(ino)?.size;
                let seq = provider::finish(
                    self.ctl,
                    provider::TX_COMMIT,
                    token,
                    size,
                    u64::try_from(written).unwrap_or(0),
                )?;
                self.lease.insert(ino, (backing, seq));
                Ok(written)
            }
            Err(error) => {
                let _ = provider::finish(self.ctl, provider::TX_ABORT, token, 0, 0);
                Err(error)
            }
        }
    }

    /// Route a truncate through the live backing resize transaction when one exists.
    fn truncate_with_backing(&mut self, ino: u64, size: u64, now: i64) -> Result<(), Errno> {
        let Some((backing, seq)) = self.lease.get(&ino).copied() else {
            return self.fs.truncate(ino, size, now);
        };
        let token = match provider::begin(self.ctl, provider::TX_RESIZE, backing, seq, 0, size, &[])
        {
            Err(Errno::ENOENT) => {
                self.lease.remove(&ino);
                return self.fs.truncate(ino, size, now);
            }
            result => result?,
        };
        match self.fs.truncate(ino, size, now) {
            Ok(()) => {
                let seq = provider::finish(self.ctl, provider::TX_COMMIT, token, size, 0)?;
                self.lease.insert(ino, (backing, seq));
                Ok(())
            }
            Err(error) => {
                let _ = provider::finish(self.ctl, provider::TX_ABORT, token, 0, 0);
                Err(error)
            }
        }
    }
}

impl<B: FifoBackend> Handler for RamfsHandler<B> {
    fn fsnode_out(
        &mut self,
        request: &[u8],
        response: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<FsNodeOut> {
        const HEADER: usize = 36;
        if response.len() < HEADER {
            return Err(Errno::EINVAL.into());
        }
        let node = FsNode::decode(request).map_err(|_| Errno::EPROTO)?;
        match node {
            FsNode::Root { .. } => {
                let stat = self.fs.stat(ROOT_INO)?;
                let reply = FsNodeReply {
                    kind: dt(stat.mode),
                    flags: 0,
                    reference: ROOT_INO,
                    cookie: 0,
                    length: 0,
                };
                let written = Self::node_header(response, reply)?;
                Ok(FsNodeOut::plain(written))
            }
            FsNode::Child {
                dir_ref,
                need_link,
                name,
            } => {
                let ino =
                    self.fs
                        .lookup_no_follow_at_checked_bytes(dir_ref, name, &ctx.credentials)?;
                let stat = self.fs.stat(ino)?;
                let kind = dt(stat.mode);
                let mut reply = FsNodeReply {
                    kind,
                    flags: 0,
                    reference: ino,
                    cookie: 0,
                    length: 0,
                };
                let mut written = Self::node_header(response, reply)?;
                if need_link && kind == u16::from(DT_LNK) {
                    let target = self.fs.readlink_named(dir_ref, name)?;
                    let capacity = response.len().saturating_sub(HEADER);
                    let length = target.len().min(capacity);
                    response[HEADER..HEADER + length].copy_from_slice(&target[..length]);
                    reply.flags |= FSNODE_FLAG_LINK;
                    reply.length = u32::try_from(length).map_err(|_| Errno::EOVERFLOW)?;
                    written = Self::node_header(response, reply)?;
                }
                Ok(FsNodeOut::plain(written + reply.length as usize))
            }
            FsNode::Parent { dir_ref } => {
                let ino = self.fs.parent_of(dir_ref)?;
                let stat = self.fs.stat(ino)?;
                let reply = FsNodeReply {
                    kind: dt(stat.mode),
                    flags: 0,
                    reference: ino,
                    cookie: 0,
                    length: 0,
                };
                let written = Self::node_header(response, reply)?;
                Ok(FsNodeOut::plain(written))
            }
            FsNode::DirRead {
                dir_ref,
                cookie,
                cap,
            } => {
                let now = self.clock();
                let capacity = usize::try_from(cap).map_err(|_| Errno::EINVAL)?;
                let capacity = capacity.min(response.len().saturating_sub(HEADER));
                let written = self.fs.readdir(
                    dir_ref,
                    cookie,
                    &mut response[HEADER..HEADER + capacity],
                    now,
                )?;
                let next = cookie.saturating_add(u64::try_from(written).unwrap_or(u64::MAX));
                let reply = FsNodeReply {
                    kind: u16::from(DT_DIR),
                    flags: 0,
                    reference: dir_ref,
                    cookie: next,
                    length: u32::try_from(written).map_err(|_| Errno::EOVERFLOW)?,
                };
                let header = Self::node_header(response, reply)?;
                Ok(FsNodeOut::plain(header + written))
            }
            FsNode::OpenFinal {
                parent,
                expected,
                wire_flags,
                mode,
                requires_dir,
                name,
            } => {
                let flags = OpenFlags::from_wire(wire_flags).map_err(|_| Errno::EINVAL)?;
                let (ino, kind, attach) = self.open_final_node(
                    parent,
                    expected,
                    flags,
                    mode,
                    requires_dir,
                    name,
                    &ctx.credentials,
                )?;
                let reply = FsNodeReply {
                    kind,
                    flags: FSNODE_FLAG_OFD,
                    reference: ino,
                    cookie: 0,
                    length: 0,
                };
                let written = Self::node_header(response, reply)?;
                Ok(FsNodeOut {
                    written,
                    attach: Some(attach),
                })
            }
            FsNode::PathFinal {
                parent,
                expected,
                second,
                second_parent,
                root,
                name,
                second_name,
                request,
            } => {
                if root != 0 && !self.under_root(root, parent)? {
                    return Err(Errno::EACCES.into());
                }
                let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
                let create = matches!(
                    decoded.call,
                    Call::Link { .. }
                        | Call::Mkdir { .. }
                        | Call::Symlink { .. }
                        | Call::Mkfifo { .. }
                        | Call::Mknod { .. }
                );
                let (ino, stat) = if create {
                    (0u64, Stat::default())
                } else {
                    let ino = self.fs.lookup_no_follow_at_checked_bytes(
                        parent,
                        name,
                        &ctx.credentials,
                    )?;
                    if expected != EXPECT_MISSING && expected != ino {
                        return Err(Errno::ESTALE.into());
                    }
                    (ino, self.fs.stat(ino)?)
                };
                let now = self.clock();
                let mut kind = dt(stat.mode);
                let mut reference = ino;
                let nested = match decoded.call {
                    Call::Lstat { .. } => CallResponse::Stat { status: 0, stat },
                    Call::Unlink { .. } | Call::Rmdir { .. } => {
                        if !self.parent_perm(
                            parent,
                            &ctx.credentials,
                            ACCESS_WRITE | ACCESS_EXEC,
                        )? {
                            return Err(Errno::EACCES.into());
                        }
                        let removed = match decoded.call {
                            Call::Unlink { .. } => self.fs.unlink_named(parent, name, now)?,
                            Call::Rmdir { .. } => self.fs.rmdir_named(parent, name, now)?,
                            _ => unreachable!(),
                        };
                        self.release_if_unreferenced(removed);
                        self.bump_dir(parent);
                        CallResponse::Status(0)
                    }
                    Call::Mkdir { mode, .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        if !self.parent_perm(
                            parent,
                            &ctx.credentials,
                            ACCESS_WRITE | ACCESS_EXEC,
                        )? {
                            return Err(Errno::EACCES.into());
                        }
                        let mode = u16::try_from((mode & 0o7777) & !ctx.credentials.umask)
                            .map_err(|_| Errno::EINVAL)?;
                        self.fs.mkdir_at_owned_bytes(
                            parent,
                            name,
                            mode,
                            ctx.credentials.euid,
                            ctx.credentials.egid,
                            now,
                        )?;
                        self.bump_dir(parent);
                        kind = u16::from(DT_DIR);
                        reference = parent;
                        CallResponse::Status(0)
                    }
                    Call::Symlink { target, .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        if !self.parent_perm(
                            parent,
                            &ctx.credentials,
                            ACCESS_WRITE | ACCESS_EXEC,
                        )? {
                            return Err(Errno::EACCES.into());
                        }
                        self.fs.symlink_at_owned_bytes(
                            parent,
                            name,
                            target,
                            ctx.credentials.euid,
                            ctx.credentials.egid,
                            now,
                        )?;
                        self.bump_dir(parent);
                        kind = u16::from(DT_LNK);
                        reference = parent;
                        CallResponse::Status(0)
                    }
                    Call::Readlink { .. } => {
                        let target = self.fs.readlink_ino(ino)?;
                        let length = CallResponse::Readlink {
                            status: 0,
                            target: &target,
                        }
                        .encode(&mut response[HEADER..])
                        .map_err(|_| Errno::EPROTO)?;
                        let header = FsNodeReply {
                            kind,
                            flags: 0,
                            reference,
                            cookie: 0,
                            length: u32::try_from(length).map_err(|_| Errno::EOVERFLOW)?,
                        };
                        let written = Self::node_header(response, header)?;
                        return Ok(FsNodeOut::plain(written + length));
                    }
                    Call::Mkfifo { mode, .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        if !self.parent_perm(
                            parent,
                            &ctx.credentials,
                            ACCESS_WRITE | ACCESS_EXEC,
                        )? {
                            return Err(Errno::EACCES.into());
                        }
                        let mode = u16::try_from((mode & 0o7777) & !ctx.credentials.umask)
                            .map_err(|_| Errno::EINVAL)?;
                        self.fs.mkfifo_at_owned_bytes(
                            parent,
                            name,
                            mode,
                            ctx.credentials.euid,
                            ctx.credentials.egid,
                            now,
                        )?;
                        self.bump_dir(parent);
                        kind = u16::from(DT_FIFO);
                        reference = parent;
                        CallResponse::Status(0)
                    }
                    Call::Mknod { mode, .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        if !self.parent_perm(
                            parent,
                            &ctx.credentials,
                            ACCESS_WRITE | ACCESS_EXEC,
                        )? {
                            return Err(Errno::EACCES.into());
                        }
                        let kind_value = mode & S_IFMT;
                        let special = match kind_value {
                            S_IFIFO => SpecialKind::Fifo,
                            S_IFCHR => SpecialKind::CharDevice,
                            S_IFBLK => SpecialKind::BlockDevice,
                            S_IFSOCK => SpecialKind::Socket,
                            _ => return Err(Errno::EINVAL.into()),
                        };
                        let mode =
                            u16::try_from((mode & (S_IFMT | 0o7777)) & !ctx.credentials.umask)
                                .map_err(|_| Errno::EINVAL)?;
                        self.fs.mknod_at_owned_bytes(
                            parent,
                            name,
                            special,
                            mode,
                            ctx.credentials.euid,
                            ctx.credentials.egid,
                            now,
                        )?;
                        self.bump_dir(parent);
                        kind = dt(u32::from(mode));
                        reference = parent;
                        CallResponse::Status(0)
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
                    Call::Chmod { mode, .. } => {
                        if !ctx.credentials.is_root() && ctx.credentials.euid != stat.uid {
                            return Err(Errno::EPERM.into());
                        }
                        let mode = u16::try_from(mode & 0o7777).map_err(|_| Errno::EINVAL)?;
                        provider::change_exec_metadata(
                            self.ctl,
                            self.lease.get(&ino).copied(),
                            || self.fs.chmod_ino(ino, mode, now),
                        )?;
                        CallResponse::Status(0)
                    }
                    Call::Chown { uid, gid, .. } | Call::Lchown { uid, gid, .. } => {
                        check_chown(&ctx.credentials, &stat, uid, gid)?;
                        provider::change_exec_metadata(
                            self.ctl,
                            self.lease.get(&ino).copied(),
                            || self.fs.chown_ino(ino, uid, gid, now),
                        )?;
                        CallResponse::Status(0)
                    }
                    Call::Utimens { atime, mtime, .. } => {
                        let explicit =
                            matches!(atime, SetTime::Set(_)) || matches!(mtime, SetTime::Set(_));
                        check_utimens(&ctx.credentials, &stat, explicit)?;
                        let atime = match atime {
                            SetTime::Set(seconds) => Some(seconds),
                            SetTime::Now => Some(now),
                            SetTime::Omit => None,
                        };
                        let mtime = match mtime {
                            SetTime::Set(seconds) => Some(seconds),
                            SetTime::Now => Some(now),
                            SetTime::Omit => None,
                        };
                        self.fs.utimens_ino(ino, atime, mtime, now)?;
                        CallResponse::Status(0)
                    }
                    Call::Rename { .. } => {
                        if second_parent == 0 || second_name.is_empty() {
                            return Err(Errno::ENOSYS.into());
                        }
                        if root != 0 && !self.under_root(root, second_parent)? {
                            return Err(Errno::EACCES.into());
                        }
                        let dest = self.fs.lookup_no_follow_at_checked_bytes(
                            second_parent,
                            second_name,
                            &ctx.credentials,
                        );
                        let dest_ino = match dest {
                            Ok(dest_ino) => {
                                if second == EXPECT_MISSING || second != dest_ino {
                                    return Err(Errno::ESTALE.into());
                                }
                                Some(dest_ino)
                            }
                            Err(Errno::ENOENT) if second == EXPECT_MISSING => None,
                            Err(Errno::ENOENT) => return Err(Errno::ESTALE.into()),
                            Err(error) => return Err(error.into()),
                        };
                        let source_parent_stat = self.fs.stat(parent)?;
                        let dest_parent_stat = self.fs.stat(second_parent)?;
                        for parent_stat in [&source_parent_stat, &dest_parent_stat] {
                            if !ctx.credentials.permitted(
                                (parent_stat.mode & 0o7777) as u16,
                                parent_stat.uid,
                                parent_stat.gid,
                                ACCESS_WRITE | ACCESS_EXEC,
                            ) {
                                return Err(Errno::EACCES.into());
                            }
                        }
                        if !ctx.credentials.sticky_delete_allowed(
                            (source_parent_stat.mode & 0o7777) as u16,
                            stat.uid,
                        ) {
                            return Err(Errno::EPERM.into());
                        }
                        if let Some(dest_ino) = dest_ino {
                            let dest_stat = self.fs.stat(dest_ino)?;
                            if !ctx.credentials.sticky_delete_allowed(
                                (dest_parent_stat.mode & 0o7777) as u16,
                                dest_stat.uid,
                            ) {
                                return Err(Errno::EPERM.into());
                            }
                        }
                        if let Some(replaced) =
                            self.fs
                                .rename_between(parent, name, second_parent, second_name, now)?
                        {
                            self.release_if_unreferenced(replaced);
                        }
                        self.bump_dir(parent);
                        self.bump_dir(second_parent);
                        CallResponse::Status(0)
                    }
                    Call::Link { .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        if second == EXPECT_MISSING {
                            return Err(Errno::EINVAL.into());
                        }
                        if root != 0 && !self.under_root(root, second)? {
                            return Err(Errno::EACCES.into());
                        }
                        let target_stat = self.fs.stat(second)?;
                        if target_stat.mode & S_IFMT == S_IFDIR {
                            return Err(Errno::EPERM.into());
                        }
                        if !self.parent_perm(
                            parent,
                            &ctx.credentials,
                            ACCESS_WRITE | ACCESS_EXEC,
                        )? {
                            return Err(Errno::EACCES.into());
                        }
                        self.fs.link_ino(parent, name, second, now)?;
                        self.bump_dir(parent);
                        kind = dt(target_stat.mode);
                        reference = second;
                        CallResponse::Status(0)
                    }
                    _ => return Err(Errno::ENOSYS.into()),
                };
                let length = nested
                    .encode(&mut response[HEADER..])
                    .map_err(|_| Errno::EPROTO)?;
                let header = FsNodeReply {
                    kind,
                    flags: 0,
                    reference,
                    cookie: 0,
                    length: u32::try_from(length).map_err(|_| Errno::EOVERFLOW)?,
                };
                let written = Self::node_header(response, header)?;
                Ok(FsNodeOut::plain(written + length))
            }
        }
    }

    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        mode: u32,
        ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let Some((file_id, expected)) = self.pending.take() else {
            return Err(Errno::EINVAL.into());
        };
        if expected != path {
            return Err(Errno::EINVAL.into());
        }
        if self.opens.len() >= MAX_OPEN_FILES {
            return Err(Errno::EMFILE.into());
        }
        let mode = raven_abi::types::umask::open_create_mode(mode, ctx.credentials.umask);
        let (ino, created) = self.open_ino(path, flags, mode, &ctx.credentials)?;
        if created && let Ok(parent) = self.parent_ino(ROOT_INO, path) {
            self.bump_dir(parent);
        }
        let stat = self.fs.stat(ino)?;
        if stat.mode & S_IFMT == S_IFIFO {
            let handle =
                self.fifos
                    .open(ino, flags.readable(), flags.writable(), flags.nonblock())?;
            self.trace(core::format_args!(
                "ramfs-trace: fifo-open path={path} ino={ino} handle={} req={} trace={}",
                handle.0,
                ctx.request.0,
                ctx.trace_id
            ));
            return Ok(Opened::Attach(handle));
        }
        self.reference(ino, flags.writable())?;
        if let Err(error) = self.opens.insert_with_id(
            file_id,
            OpenState {
                ino,
                writer: flags.writable(),
                dir_generation: None,
                append: flags.append(),
            },
            flags,
        ) {
            self.dereference(ino, flags.writable());
            return Err(error.into());
        }
        self.trace(core::format_args!(
            "ramfs-trace: open file={file_id} path={path} ino={ino} req={} trace={}",
            ctx.request.0,
            ctx.trace_id
        ));
        Ok(Opened::File(file_id))
    }

    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        if offset != 0 {
            return Err(Errno::EINVAL.into());
        }
        let (ino, cursor, flags) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file.ino, open.cursor(), open.flags)
        };
        if !flags.readable() {
            return Err(Errno::EBADF.into());
        }
        let stat = self.fs.stat(ino)?;
        let read = if stat.mode & S_IFMT == S_IFDIR {
            let current = self.dir_generations.get(&ino).copied().unwrap_or(0);
            let recorded = {
                let open = self.opens.get_mut(file).ok_or(Errno::EBADF)?;
                match open.file.dir_generation {
                    Some(generation) => Some(generation),
                    None => {
                        open.file.dir_generation = Some(current);
                        Some(current)
                    }
                }
            };
            if recorded != Some(current) {
                return Err(Errno::EINVAL.into());
            }
            self.fs.readdir(ino, cursor, buffer, self.clock())?
        } else {
            self.read_with_resident(ino, cursor, buffer)?
        };
        self.opens
            .get_mut(file)
            .ok_or(Errno::EBADF)?
            .advance(read)?;
        Ok(read)
    }

    fn read_with(
        &mut self,
        file: u64,
        offset: u64,
        buffer: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        if self.trace {
            self.trace(core::format_args!(
                "ramfs-trace: read file={file} off={offset} len={} ptr={:p} head={:?} req={} trace={}",
                buffer.len(),
                buffer.as_ptr(),
                head(buffer),
                ctx.request.0,
                ctx.trace_id
            ));
        }
        let result = self.read(file, offset, buffer);
        match &result {
            Ok(bytes) => self.trace(core::format_args!(
                "ramfs-trace: read-reply file={file} bytes={bytes} head={:?}",
                head(buffer)
            )),
            Err(HandlerError::Errno(error)) => self.trace(core::format_args!(
                "ramfs-trace: read-reply file={file} errno={}",
                error.description()
            )),
            Err(HandlerError::Defer(token)) => self.trace(core::format_args!(
                "ramfs-trace: read-reply file={file} defer={token}"
            )),
        }
        result
    }

    fn write(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
        if offset != 0 {
            return Err(Errno::EINVAL.into());
        }
        let (ino, cursor, flags, append) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file.ino, open.cursor(), open.flags, open.file.append)
        };
        if !flags.writable() {
            return Err(Errno::EBADF.into());
        }
        let stat = self.fs.stat(ino)?;
        if stat.mode & S_IFMT == S_IFDIR {
            return Err(Errno::EISDIR.into());
        }
        let start = if append { stat.size } else { cursor };
        let written = self.write_with_backing(ino, start, buffer)?;
        self.opens
            .get_mut(file)
            .ok_or(Errno::EBADF)?
            .set_cursor(start.saturating_add(written as u64));
        Ok(written)
    }

    fn write_with(
        &mut self,
        file: u64,
        offset: u64,
        buffer: &[u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        if self.trace {
            self.trace(core::format_args!(
                "ramfs-trace: write file={file} off={offset} len={} ptr={:p} head={:?} req={} trace={}",
                buffer.len(),
                buffer.as_ptr(),
                head(buffer),
                ctx.request.0,
                ctx.trace_id
            ));
        }
        let result = self.write(file, offset, buffer);
        match &result {
            Ok(bytes) => self.trace(core::format_args!(
                "ramfs-trace: write-reply file={file} bytes={bytes} head={:?}",
                head(buffer)
            )),
            Err(HandlerError::Errno(error)) => self.trace(core::format_args!(
                "ramfs-trace: write-reply file={file} errno={}",
                error.description()
            )),
            Err(HandlerError::Defer(token)) => self.trace(core::format_args!(
                "ramfs-trace: write-reply file={file} defer={token}"
            )),
        }
        result
    }

    fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        let (ino, flags) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file.ino, open.flags)
        };
        if !flags.readable() && !flags.executable() {
            return Err(Errno::EBADF.into());
        }
        let stat = self.fs.stat(ino)?;
        if stat.mode & S_IFMT == S_IFDIR {
            return Err(Errno::EISDIR.into());
        }
        Ok(self.read_with_resident(ino, offset, buffer)?)
    }

    fn pwrite(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
        let (ino, flags) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file.ino, open.flags)
        };
        if !flags.writable() {
            return Err(Errno::EBADF.into());
        }
        let stat = self.fs.stat(ino)?;
        if stat.mode & S_IFMT == S_IFDIR {
            return Err(Errno::EISDIR.into());
        }
        Ok(self.write_with_backing(ino, offset, buffer)?)
    }

    fn seek(&mut self, file: u64, offset: i64, whence: u32) -> HandlerResult<u64> {
        let (ino, cursor) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file.ino, open.cursor())
        };
        let size = if whence == 2 {
            self.fs.stat(ino)?.size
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
        if let Some(state) = self.opens.close(file)? {
            self.dereference(state.ino, state.writer);
        }
        Ok(())
    }

    fn dup(&mut self, file: u64) -> HandlerResult<u64> {
        Ok(self.opens.dup(file)?)
    }

    fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
        let ino = self.opens.get(file).ok_or(Errno::EBADF)?.file.ino;
        Ok(self.fs.stat(ino)?)
    }

    fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
        self.call_checked(file, request, response, &Credentials::ROOT)
    }

    fn call_with(
        &mut self,
        file: u64,
        request: &[u8],
        response: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<CallReply> {
        // The kernel mints managed page requests with scheme file id zero; a client OFD id
        // starts at one, so a client call can never reach the provider page lane.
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
        let written = self.call_checked(file, request, response, &ctx.credentials)?;
        Ok(CallReply::new(written))
    }
}

impl<B: FifoBackend> RamfsHandler<B> {
    /// Turn one client `OP_FILE_MAP` into a provider grant for the exact requested window.
    fn map_grant(&mut self, file: u64, map: FileMapRequest) -> HandlerResult<CallReply> {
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
        let (ino, flags) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file.ino, open.flags)
        };
        if !(flags.readable() || flags.executable() && !map.shared()) {
            return Err(Errno::EBADF.into());
        }
        if map.len == 0
            || !map.offset.is_multiple_of(PAGE)
            || !map.len.is_multiple_of(PAGE)
            || map.offset.checked_add(map.len).is_none()
        {
            return Err(Errno::EINVAL.into());
        }
        let stat = self.fs.stat(ino)?;
        if stat.mode & S_IFMT != S_IFREG {
            return Err(Errno::ENODEV.into());
        }
        let shared = map.shared();
        if shared && map.prot & PROT_WRITE != 0 && !flags.writable() {
            return Err(Errno::EACCES.into());
        }
        if text && self.refs.get(&ino).is_some_and(|pins| pins.writers != 0) {
            return Err(Errno::ETXTBSY.into());
        }
        let max_prot = if text {
            map.prot
        } else if shared && !flags.writable() {
            PROT_READ
        } else {
            PROT_READ | PROT_WRITE
        };
        let (grant, lease) = provider::grant(
            self.ctl,
            shared,
            ino,
            ino.max(1),
            stat.size,
            map.offset,
            map.len,
            max_prot,
        )?;
        let mut rights = Rights::READ.union(Rights::MAP).union(Rights::TRANSFER);
        if text {
            rights = rights.union(Rights::EXEC);
        }
        if shared && flags.writable() {
            rights = rights.union(Rights::WRITE);
        }
        if !self.backings.contains_key(&lease.backing) {
            if let Err(error) = self.reference(ino, false) {
                let _ = provider::close_grant(grant);
                return Err(error.into());
            }
            self.backings.insert(lease.backing, ino);
        }
        self.lease.insert(ino, (lease.backing, lease.seq));
        let mut reply = CallReply::new(0);
        reply.attach(grant, rights.bits())?;
        Ok(reply)
    }

    /// Service one provider-owned page operation.
    fn managed(&mut self, packet: ManagedPacket, ctx: &Ctx) -> HandlerResult<CallReply> {
        let Some(key) = packet.key() else {
            return Err(Errno::EINVAL.into());
        };
        if key.ino == 0 {
            return Err(Errno::EINVAL.into());
        }
        match packet.op {
            FILE_PAGE_IN => {
                let offset = packet.page.saturating_mul(PAGE);
                let stat = self.fs.stat(key.ino)?;
                if offset >= stat.size {
                    return Err(Errno::ENXIO.into());
                }
                let valid =
                    usize::try_from((stat.size - offset).min(PAGE)).map_err(|_| Errno::EIO)?;
                let mut buffer = alloc::vec![0u8; valid];
                let read = self.fs.read(key.ino, offset, &mut buffer, self.clock())?;
                if read != valid {
                    return Err(Errno::EIO.into());
                }
                provider::page_bytes_in(ctx.request, packet.token, &buffer)?;
                Ok(CallReply::new(0))
            }
            FILE_PAGE_OUT => {
                let offset = packet.page.saturating_mul(PAGE);
                let stat = self.fs.stat(key.ino)?;
                if offset >= stat.size {
                    return Err(Errno::ENXIO.into());
                }
                let valid =
                    usize::try_from((stat.size - offset).min(PAGE)).map_err(|_| Errno::EIO)?;
                let mut buffer = alloc::vec![0u8; valid];
                provider::page_bytes_out(ctx.request, packet.token, &mut buffer)?;
                let written = self.fs.write(key.ino, offset, &buffer, self.clock())?;
                if written != valid {
                    return Err(Errno::EIO.into());
                }
                Ok(CallReply::new(0))
            }
            FILE_FLUSH => Ok(CallReply::new(0)),
            FILE_RELEASE => {
                if let Some(ino) = self.backings.remove(&packet.backing) {
                    if self
                        .lease
                        .get(&ino)
                        .is_some_and(|(backing, _)| *backing == packet.backing)
                    {
                        self.lease.remove(&ino);
                    }
                    self.dereference(ino, false);
                }
                Ok(CallReply::new(0))
            }
            _ => Err(Errno::EINVAL.into()),
        }
    }
}

impl<B: FifoBackend> RamfsHandler<B> {
    /// Like FreeBSD F_SETFL/vn_write, the append flag belongs to the shared OFD;
    /// changing it must not change access rights or a separately opened description.
    fn append_call(
        &mut self,
        file: u64,
        op: u16,
        request: &[u8],
        response: &mut [u8],
    ) -> HandlerResult<usize> {
        let flags = u32::from_le_bytes(request[4..8].try_into().map_err(|_| Errno::EPROTO)?);
        if flags & !1 != 0 || request[8..16].iter().any(|byte| *byte != 0) {
            return Self::status(response, Err(Errno::EINVAL));
        }
        let needed = if op == OP_GET_APPEND { 8 } else { 4 };
        if response.len() < needed {
            return Err(Errno::EPROTO.into());
        }
        let open = self.opens.get_mut(file).ok_or(Errno::EBADF)?;
        if op == OP_GET_APPEND {
            response[..4].copy_from_slice(&0i32.to_le_bytes());
            response[4..8].copy_from_slice(&u32::from(open.file.append).to_le_bytes());
            return Ok(8);
        }
        open.file.append = flags & 1 != 0;
        Self::status(response, Ok(()))
    }

    fn call_checked(
        &mut self,
        file: u64,
        request: &[u8],
        response: &mut [u8],
        creds: &Credentials,
    ) -> HandlerResult<usize> {
        if let Some(op) = raw_append_op(request) {
            return self.append_call(file, op, request, response);
        }
        let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
        let dir_ino = self.opens.get(file).ok_or(Errno::EBADF)?.file.ino;
        let now = self.clock();
        match decoded.call {
            Call::Mkdir { mode, path } => {
                let path = text(path)?;
                let (parent, _, parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, path, creds)?;
                if !creds.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                let result = self
                    .fs
                    .mkdir_at_owned(
                        dir_ino,
                        path,
                        u16::try_from((mode & 0o7777) & !creds.umask).map_err(|_| Errno::EINVAL)?,
                        creds.euid,
                        creds.egid,
                        now,
                    )
                    .map(|_| ());
                if result.is_ok() {
                    self.bump_dir(parent);
                }
                Self::status(response, result)
            }
            Call::Unlink { path } => {
                let path = text(path)?;
                let (parent, _, parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, path, creds)?;
                if !creds.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                let ino = self.fs.lookup_no_follow_at_checked(dir_ino, path, creds)?;
                let target = self.fs.stat(ino)?;
                if !creds.sticky_delete_allowed((parent_stat.mode & 0o7777) as u16, target.uid) {
                    return Self::status(response, Err(Errno::EPERM));
                }
                let result = self.fs.unlink_at(dir_ino, path, now);
                if result.is_ok() {
                    self.bump_dir(parent);
                }
                Self::status_with_ino(response, result, self)
            }
            Call::Rmdir { path } => {
                let path = text(path)?;
                let (parent, _, parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, path, creds)?;
                if !creds.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                let ino = self.fs.lookup_no_follow_at_checked(dir_ino, path, creds)?;
                let target = self.fs.stat(ino)?;
                if !creds.sticky_delete_allowed((parent_stat.mode & 0o7777) as u16, target.uid) {
                    return Self::status(response, Err(Errno::EPERM));
                }
                let result = self.fs.rmdir_at(dir_ino, path, now);
                if result.is_ok() {
                    self.bump_dir(parent);
                }
                Self::status_with_ino(response, result, self)
            }
            Call::Rename { from, to } => {
                let from = text(from)?;
                let to = text(to)?;
                let (from_parent, _, from_parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, from, creds)?;
                let (to_parent, _, to_parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, to, creds)?;
                for parent_stat in [from_parent_stat, to_parent_stat] {
                    if !creds.permitted(
                        (parent_stat.mode & 0o7777) as u16,
                        parent_stat.uid,
                        parent_stat.gid,
                        ACCESS_WRITE | ACCESS_EXEC,
                    ) {
                        return Self::status(response, Err(Errno::EACCES));
                    }
                }
                let source = self.fs.lookup_no_follow_at_checked(dir_ino, from, creds)?;
                let source_stat = self.fs.stat(source)?;
                if !creds
                    .sticky_delete_allowed((from_parent_stat.mode & 0o7777) as u16, source_stat.uid)
                {
                    return Self::status(response, Err(Errno::EPERM));
                }
                if let Ok(existing) = self.fs.lookup_no_follow_at_checked(dir_ino, to, creds) {
                    let existing_stat = self.fs.stat(existing)?;
                    if !creds.sticky_delete_allowed(
                        (to_parent_stat.mode & 0o7777) as u16,
                        existing_stat.uid,
                    ) {
                        return Self::status(response, Err(Errno::EPERM));
                    }
                }
                match self.fs.rename_at(dir_ino, from, to, now) {
                    Ok(replaced) => {
                        self.bump_dir(from_parent);
                        self.bump_dir(to_parent);
                        if let Some(ino) = replaced {
                            self.release_if_unreferenced(ino);
                        }
                        Self::status(response, Ok(()))
                    }
                    Err(error) => Self::status(response, Err(error)),
                }
            }
            Call::Truncate { size } => {
                let open = self.opens.get(file).ok_or(Errno::EBADF)?;
                let stat = self.fs.stat(open.file.ino)?;
                if stat.mode & S_IFMT == S_IFDIR {
                    return Err(Errno::EISDIR.into());
                }
                if !creds.permitted(
                    (stat.mode & 0o7777) as u16,
                    stat.uid,
                    stat.gid,
                    ACCESS_WRITE,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                Self::status(
                    response,
                    self.truncate_with_backing(open.file.ino, size, self.clock()),
                )
            }
            Call::Fallocate { offset, len } => {
                let open = self.opens.get(file).ok_or(Errno::EBADF)?;
                let stat = self.fs.stat(open.file.ino)?;
                if stat.mode & S_IFMT == S_IFDIR {
                    return Err(Errno::EISDIR.into());
                }
                if !creds.permitted(
                    (stat.mode & 0o7777) as u16,
                    stat.uid,
                    stat.gid,
                    ACCESS_WRITE,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                let end = offset.checked_add(len).ok_or(Errno::EINVAL)?;
                // ramfs has no sparse holes: reserve by extending to the range end only.
                if end <= stat.size {
                    return Self::status(response, Ok(()));
                }
                Self::status(
                    response,
                    self.truncate_with_backing(open.file.ino, end, self.clock()),
                )
            }
            Call::Symlink { path, target } => {
                let path = text(path)?;
                let (parent, _, parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, path, creds)?;
                if !creds.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                let result = self
                    .fs
                    .symlink_at_owned(dir_ino, path, target, creds.euid, creds.egid, now)
                    .map(|_| ());
                if result.is_ok() {
                    self.bump_dir(parent);
                }
                Self::status(response, result)
            }
            Call::Readlink { path } => {
                let path = text(path)?;
                let ino = self.fs.lookup_no_follow_at_checked(dir_ino, path, creds)?;
                let target = self.fs.readlink_at(dir_ino, path)?;
                let _ = ino;
                CallResponse::Readlink {
                    status: 0,
                    target: &target,
                }
                .encode(response)
                .map_err(|_| Errno::EPROTO.into())
            }
            Call::Lstat { path } => {
                let path = text(path)?;
                let ino = self.fs.lookup_no_follow_at_checked(dir_ino, path, creds)?;
                let stat = self.fs.stat(ino)?;
                CallResponse::Stat { status: 0, stat }
                    .encode(response)
                    .map_err(|_| Errno::EPROTO.into())
            }
            Call::Chmod { mode, path } => {
                let path = text(path)?;
                let ino = self.fs.lookup_at_checked(dir_ino, path, creds)?;
                let stat = self.fs.stat(ino)?;
                if !creds.is_root() && creds.euid != stat.uid {
                    return Self::status(response, Err(Errno::EPERM));
                }
                let mode = u16::try_from(mode).map_err(|_| Errno::EINVAL)?;
                let result =
                    provider::change_exec_metadata(self.ctl, self.lease.get(&ino).copied(), || {
                        self.fs.chmod_ino(ino, mode, now)
                    });
                Self::status(response, result)
            }
            Call::Link { path, target } => {
                let path = text(path)?;
                let target = text(target)?;
                let (parent, _, parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, path, creds)?;
                if !creds.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                if let Err(error) = self.fs.lookup_no_follow_at_checked(dir_ino, target, creds) {
                    return Self::status(response, Err(error));
                }
                let result = self.fs.link_at(dir_ino, path, target, now);
                if result.is_ok() {
                    self.bump_dir(parent);
                }
                Self::status(response, result)
            }
            Call::Chown { uid, gid, path } | Call::Lchown { uid, gid, path } => {
                let path = text(path)?;
                let follow = matches!(decoded.call, Call::Chown { .. });
                let ino = if follow {
                    self.fs.lookup_at_checked(dir_ino, path, creds)?
                } else {
                    self.fs.lookup_no_follow_at_checked(dir_ino, path, creds)?
                };
                let stat = self.fs.stat(ino)?;
                if let Err(error) = check_chown(creds, &stat, uid, gid) {
                    return Self::status(response, Err(error));
                }
                let result =
                    provider::change_exec_metadata(self.ctl, self.lease.get(&ino).copied(), || {
                        self.fs.chown_ino(ino, uid, gid, now)
                    });
                Self::status(response, result)
            }
            Call::Fchown { uid, gid } => {
                let ino = self.opens.get(file).ok_or(Errno::EBADF)?.file.ino;
                let stat = self.fs.stat(ino)?;
                if let Err(error) = check_chown(creds, &stat, uid, gid) {
                    return Self::status(response, Err(error));
                }
                let result =
                    provider::change_exec_metadata(self.ctl, self.lease.get(&ino).copied(), || {
                        self.fs.chown_ino(ino, uid, gid, now)
                    });
                Self::status(response, result)
            }
            Call::Mkfifo { mode, path } => {
                let path = text(path)?;
                let (parent, _, parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, path, creds)?;
                if !creds.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                let result = self
                    .fs
                    .mkfifo_at_owned(
                        dir_ino,
                        path,
                        u16::try_from((mode & 0o7777) & !creds.umask).map_err(|_| Errno::EINVAL)?,
                        creds.euid,
                        creds.egid,
                        now,
                    )
                    .map(|_| ());
                if result.is_ok() {
                    self.bump_dir(parent);
                }
                Self::status(response, result)
            }
            Call::Mknod { mode, dev, path } => {
                let path = text(path)?;
                let _ = dev;
                let (parent, _, parent_stat) =
                    self.fs.parent_and_name_checked(dir_ino, path, creds)?;
                if !creds.permitted(
                    (parent_stat.mode & 0o7777) as u16,
                    parent_stat.uid,
                    parent_stat.gid,
                    ACCESS_WRITE | ACCESS_EXEC,
                ) {
                    return Self::status(response, Err(Errno::EACCES));
                }
                let kind = match mode & S_IFMT {
                    S_IFIFO => SpecialKind::Fifo,
                    S_IFCHR => SpecialKind::CharDevice,
                    S_IFBLK => SpecialKind::BlockDevice,
                    S_IFSOCK => SpecialKind::Socket,
                    _ => return Self::status(response, Err(Errno::EINVAL)),
                };
                let result = self
                    .fs
                    .mknod_at_owned(
                        dir_ino,
                        path,
                        kind,
                        u16::try_from((mode & (S_IFMT | 0o7777)) & !creds.umask)
                            .map_err(|_| Errno::EINVAL)?,
                        creds.euid,
                        creds.egid,
                        now,
                    )
                    .map(|_| ());
                if result.is_ok() {
                    self.bump_dir(parent);
                }
                Self::status(response, result)
            }
            Call::Utimens {
                path,
                atime,
                mtime,
                follow,
            } => {
                let path = text(path)?;
                let ino = if follow {
                    self.fs.lookup_at_checked(dir_ino, path, creds)?
                } else {
                    self.fs.lookup_no_follow_at_checked(dir_ino, path, creds)?
                };
                let stat = self.fs.stat(ino)?;
                let explicit = matches!(atime, SetTime::Set(_)) || matches!(mtime, SetTime::Set(_));
                if let Err(error) = check_utimens(creds, &stat, explicit) {
                    return Self::status(response, Err(error));
                }
                let atime = match atime {
                    SetTime::Set(seconds) => Some(seconds),
                    SetTime::Now => Some(now),
                    SetTime::Omit => None,
                };
                let mtime = match mtime {
                    SetTime::Set(seconds) => Some(seconds),
                    SetTime::Now => Some(now),
                    SetTime::Omit => None,
                };
                Self::status(
                    response,
                    self.fs.utimens_at(dir_ino, path, atime, mtime, follow, now),
                )
            }
            Call::Statvfs => {
                let statvfs: StatVfs = self.fs.statfs().into();
                CallResponse::StatVfs { status: 0, statvfs }
                    .encode(response)
                    .map_err(|_| Errno::EPROTO.into())
            }
            Call::Sync => Self::status(response, Ok(())),
            Call::Access { mode, path } => {
                let path = text(path)?;
                let ino = self.fs.lookup_at_checked(dir_ino, path, creds)?;
                let stat = self.fs.stat(ino)?;
                let allowed = creds.permitted_real(
                    (stat.mode & 0o7777) as u16,
                    stat.uid,
                    stat.gid,
                    mode as u16,
                );
                Self::status(response, if allowed { Ok(()) } else { Err(Errno::EACCES) })
            }
            Call::Mount { .. } | Call::Umount { .. } | Call::Mmap { .. } | Call::GetCwd => {
                Self::status(response, Err(Errno::ENOSYS))
            }
            Call::Statfs => {
                let statfs: StatFs = self.fs.statfs();
                CallResponse::StatFs { status: 0, statfs }
                    .encode(response)
                    .map_err(|_| Errno::EPROTO.into())
            }
        }
    }
}

fn text(bytes: &[u8]) -> Result<&str, Errno> {
    core::str::from_utf8(bytes).map_err(|_| Errno::EINVAL)
}

/// POSIX ownership rules: root may change anything; an owner may keep the uid and select a group
/// they belong to.
fn check_chown(creds: &Credentials, stat: &Stat, uid: u32, gid: u32) -> Result<(), Errno> {
    if creds.is_root() {
        return Ok(());
    }
    if creds.euid != stat.uid {
        return Err(Errno::EPERM);
    }
    if uid != u32::MAX && uid != stat.uid {
        return Err(Errno::EPERM);
    }
    if gid != u32::MAX && gid != stat.gid && !creds.in_group(gid) {
        return Err(Errno::EPERM);
    }
    Ok(())
}

/// Arbitrary timestamps need ownership; `UTIME_NOW`/`UTIME_OMIT` also accept write permission.
fn check_utimens(creds: &Credentials, stat: &Stat, explicit: bool) -> Result<(), Errno> {
    if creds.is_root() || creds.euid == stat.uid {
        return Ok(());
    }
    if explicit {
        return Err(Errno::EPERM);
    }
    if creds.permitted(
        (stat.mode & 0o7777) as u16,
        stat.uid,
        stat.gid,
        ACCESS_WRITE,
    ) {
        Ok(())
    } else {
        Err(Errno::EACCES)
    }
}

fn seek_target(base: u64, offset: i64) -> Option<u64> {
    let target = i128::from(base).checked_add(i128::from(offset))?;
    if target < 0 || target > u64::MAX as i128 {
        return None;
    }
    Some(target as u64)
}

#[cfg(test)]
#[path = "handler_ut.rs"]
mod tests;
