// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The read-only filesystem handler.
//!
//! The handler owns the open-file table and turns S11 operations into calls on
//! a [`FileSystem`].  It is independent of UFS and of the target, so the
//! directory-cursor and error rules are covered by host tests.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_pager::managed::{
    FILE_FLUSH, FILE_PAGE_IN, FILE_PAGE_IN_RUN, FILE_PAGE_OUT, FILE_RELEASE, ManagedPacket,
};
use raven_proto_fs::{
    ACCESS_EXEC, ACCESS_READ, ACCESS_WRITE, CALL_HEADER_LEN, Call, CallRequest, CallResponse,
    Credentials, DT_BLK, DT_CHR, DT_DIR, DT_FIFO, DT_LNK, DT_REG, DT_SOCK, EXPECT_MISSING,
    FILE_MAP_LEN, FSNODE_FLAG_LINK, FSNODE_FLAG_OFD, FileMapRequest, FsNode, FsNodeReply, MAX_PATH,
    OpenFlags, PROT_EXEC, PROT_MASK, PROT_READ, PROT_WRITE, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO,
    S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK, SetTime, Stat, StatFs, StatVfs, WIRE_OPEN_APPEND,
};
use raven_scheme::{
    CallReply, Ctx, FsNodeOut, Handler, HandlerResult, OpenTable, Opened, provider,
};

/// Aggregate open-file-description budget.
pub const MAX_OPEN_FILES: usize = 256;

/// Managed page size.
const PAGE: u64 = 4096;

/// V1 FS control op: change the OFD append flag.
const OP_SET_APPEND: u16 = 26;
/// V1 FS control op: report the OFD append flag.
const OP_GET_APPEND: u16 = 27;

fn raw_append_op(request: &[u8]) -> Option<u16> {
    if request.len() != CALL_HEADER_LEN {
        return None;
    }
    if u16::from_le_bytes([request[0], request[1]]) != raven_proto_fs::VERSION {
        return None;
    }
    let op = u16::from_le_bytes([request[2], request[3]]);
    matches!(op, OP_SET_APPEND | OP_GET_APPEND).then_some(op)
}

/// The filesystem operations the handler needs.
///
/// The inode type is an opaque `u32` to the handler; only the filesystem
/// adapter interprets it.
pub trait FileSystem {
    /// Resolve a path, following a final symbolic link.
    fn resolve(&mut self, path: &[u8]) -> Result<u32, Errno>;

    /// Resolve a path without following a final symbolic link.
    fn resolve_nofollow(&mut self, path: &[u8]) -> Result<u32, Errno>;

    /// The provider's root inode.
    fn root(&self) -> u32 {
        2
    }

    /// Resolve one child of `dir` without following a final link.
    fn lookup_child(&mut self, dir: u32, name: &[u8]) -> Result<u32, Errno> {
        let _ = (dir, name);
        Err(Errno::ENOSYS)
    }

    /// Parent directory of `ino`; the root is its own parent.
    fn parent_of(&mut self, ino: u32) -> Result<u32, Errno> {
        let _ = ino;
        Err(Errno::ENOSYS)
    }

    /// Whether `node` descends from `root` in the provider's parent chain.
    fn under_root(&mut self, root: u32, node: u32) -> Result<bool, Errno> {
        let mut current = node;
        for _ in 0..4096 {
            if current == root {
                return Ok(true);
            }
            let parent = self.parent_of(current)?;
            if parent == current {
                return Ok(false);
            }
            current = parent;
        }
        Err(Errno::ELOOP)
    }

    /// Set the mode of an already-resolved inode.
    fn chmod_ino(&mut self, ino: u32, mode: u16) -> Result<(), Errno> {
        let _ = (ino, mode);
        Err(Errno::ENOSYS)
    }

    /// Change the owner of an already-resolved inode.
    fn chown_ino(&mut self, ino: u32, uid: u32, gid: u32) -> Result<(), Errno> {
        let _ = (ino, uid, gid);
        Err(Errno::ENOSYS)
    }

    /// Set the timestamps of an already-resolved inode.
    fn utimens_ino(
        &mut self,
        ino: u32,
        atime: Option<i64>,
        mtime: Option<i64>,
    ) -> Result<(), Errno> {
        let _ = (ino, atime, mtime);
        Err(Errno::ENOSYS)
    }

    /// Remove one non-directory entry under `parent` with the exact byte name.
    fn unlink_at(&mut self, parent: u32, name: &[u8]) -> Result<(), Errno> {
        let _ = (parent, name);
        Err(Errno::EROFS)
    }

    /// Remove one empty directory under `parent` with the exact byte name.
    fn rmdir_at(&mut self, parent: u32, name: &[u8]) -> Result<(), Errno> {
        let _ = (parent, name);
        Err(Errno::EROFS)
    }

    /// Rename one entry between two pinned parents with exact byte names.
    fn rename_at(
        &mut self,
        from_parent: u32,
        from_name: &[u8],
        to_parent: u32,
        to_name: &[u8],
    ) -> Result<(), Errno> {
        let _ = (from_parent, from_name, to_parent, to_name);
        Err(Errno::ENOSYS)
    }

    /// Create a hard link `name` under `parent` to the pinned `target` inode.
    fn link_at(&mut self, parent: u32, name: &[u8], target: u32) -> Result<(), Errno> {
        let _ = (parent, name, target);
        Err(Errno::ENOSYS)
    }
    /// Create a directory `name` under `parent`.
    fn mkdir_at(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
    ) -> Result<(), Errno> {
        let _ = (parent, name, mode, uid, gid);
        Err(Errno::ENOSYS)
    }

    /// Create a symbolic link `name` under `parent` pointing to `target`.
    fn symlink_at(
        &mut self,
        parent: u32,
        name: &[u8],
        target: &[u8],
        uid: u32,
        gid: u32,
    ) -> Result<(), Errno> {
        let _ = (parent, name, target, uid, gid);
        Err(Errno::ENOSYS)
    }

    /// Create a FIFO `name` under `parent`.
    fn mkfifo_at(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
    ) -> Result<(), Errno> {
        let _ = (parent, name, mode, uid, gid);
        Err(Errno::ENOSYS)
    }

    /// Create a special node `name` under `parent`.
    fn mknod_at(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        dev: u32,
        uid: u32,
        gid: u32,
    ) -> Result<(), Errno> {
        let _ = (parent, name, mode, dev, uid, gid);
        Err(Errno::ENOSYS)
    }

    /// Create a regular file under `parent` with the exact byte name.
    fn create_file_at(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
        exclusive: bool,
    ) -> Result<u32, Errno> {
        let _ = (parent, name, mode, uid, gid, exclusive);
        Err(Errno::EROFS)
    }

    /// Read inode attributes.
    fn stat(&mut self, ino: u32) -> Result<Stat, Errno>;

    /// Read file data at `offset`; a short read is end-of-file.
    fn read(&mut self, ino: u32, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno>;

    /// Raw data source for a managed miss, without re-entering the pager.
    fn read_pager(&mut self, ino: u32, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        self.read(ino, offset, buffer)
    }

    /// Optionally include adjacent data from the same existing I/O span.
    fn read_pager_prefix(
        &mut self,
        ino: u32,
        offset: u64,
        buffer: &mut [u8],
        demand: usize,
    ) -> Result<usize, Errno> {
        let prefix = buffer.get_mut(..demand).ok_or(Errno::EINVAL)?;
        self.read_pager(ino, offset, prefix)
    }

    /// Read the next packed directory entries from `cookie`; returns bytes and
    /// the next cookie.
    fn readdir(&mut self, ino: u32, cookie: u64, buffer: &mut [u8]) -> Result<(usize, u64), Errno>;

    /// Read a symbolic-link target.
    fn readlink(&mut self, ino: u32, buffer: &mut [u8]) -> Result<usize, Errno>;

    /// Filesystem statistics.
    fn statfs(&self) -> StatFs;

    /// Whether the mount is currently read-only.
    fn is_read_only(&self) -> bool {
        true
    }

    /// Create a regular file at `path` owned by `uid`/`gid`; when `exclusive` is set an existing
    /// file is an error.
    fn create_file(
        &mut self,
        path: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
        exclusive: bool,
    ) -> Result<u32, Errno> {
        let _ = (path, mode, uid, gid, exclusive);
        Err(Errno::EROFS)
    }

    /// Create a directory owned by `uid`/`gid`.
    fn mkdir(&mut self, path: &[u8], mode: u16, uid: u32, gid: u32) -> Result<(), Errno> {
        let _ = (path, mode, uid, gid);
        Err(Errno::EROFS)
    }

    /// Remove one non-directory entry and return its inode.
    ///
    /// The inode is only unlinked; the server calls [`FileSystem::inactive`] when the last
    /// open description closes.
    fn unlink(&mut self, path: &[u8]) -> Result<u32, Errno> {
        let _ = path;
        Err(Errno::EROFS)
    }

    /// Remove one empty directory and return its inode.
    fn rmdir(&mut self, path: &[u8]) -> Result<u32, Errno> {
        let _ = path;
        Err(Errno::EROFS)
    }

    /// Rename one entry; a replaced zero-link target is returned for deferred retirement.
    fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<Option<u32>, Errno> {
        let _ = (from, to);
        Err(Errno::EROFS)
    }

    /// Free a zero-link inode after the last open description closes.
    fn inactive(&mut self, ino: u32) -> Result<(), Errno> {
        let _ = ino;
        Ok(())
    }

    /// Whether `ino` has no directory links left.
    fn is_unlinked(&mut self, ino: u32) -> Result<bool, Errno> {
        let _ = ino;
        Ok(false)
    }

    /// Create a symbolic link owned by `uid`/`gid`.
    fn symlink(&mut self, path: &[u8], target: &[u8], uid: u32, gid: u32) -> Result<(), Errno> {
        let _ = (path, target, uid, gid);
        Err(Errno::EROFS)
    }

    /// Create a hard link.
    fn link(&mut self, path: &[u8], target: &[u8]) -> Result<(), Errno> {
        let _ = (path, target);
        Err(Errno::EROFS)
    }

    /// Change permission bits.
    fn chmod(&mut self, path: &[u8], mode: u16) -> Result<(), Errno> {
        let _ = (path, mode);
        Err(Errno::EROFS)
    }

    /// Change ownership of `path`, optionally following a final symlink.
    fn chown(&mut self, path: &[u8], uid: u32, gid: u32, follow: bool) -> Result<(), Errno> {
        let _ = (path, uid, gid, follow);
        Err(Errno::EROFS)
    }

    /// Change ownership of an open inode.
    fn fchown(&mut self, ino: u32, uid: u32, gid: u32) -> Result<(), Errno> {
        let _ = (ino, uid, gid);
        Err(Errno::EROFS)
    }

    /// Set atime/mtime of `path`; `None` leaves that timestamp unchanged.
    fn utimens(
        &mut self,
        path: &[u8],
        atime: Option<i64>,
        mtime: Option<i64>,
        follow: bool,
    ) -> Result<(), Errno> {
        let _ = (path, atime, mtime, follow);
        Err(Errno::EROFS)
    }

    /// Create a FIFO owned by `uid`/`gid`.
    fn mkfifo(&mut self, path: &[u8], mode: u16, uid: u32, gid: u32) -> Result<(), Errno> {
        let _ = (path, mode, uid, gid);
        Err(Errno::EROFS)
    }

    /// Create a special node owned by `uid`/`gid`; `mode` carries the file type.
    fn mknod(&mut self, path: &[u8], mode: u16, dev: u32, uid: u32, gid: u32) -> Result<(), Errno> {
        let _ = (path, mode, dev, uid, gid);
        Err(Errno::EROFS)
    }

    /// Change the open file's length.
    fn truncate(&mut self, ino: u32, size: u64) -> Result<(), Errno> {
        let _ = (ino, size);
        Err(Errno::EROFS)
    }

    /// Reserve the whole `[offset, offset + len)` range of the open file.
    ///
    /// The default reports the operation as unsupported; a filesystem that can reserve blocks
    /// overrides it. It must never shrink a concurrent extension.
    fn fallocate(&mut self, ino: u32, offset: u64, len: u64) -> Result<(), Errno> {
        let _ = (ino, offset, len);
        Err(Errno::EOPNOTSUPP)
    }

    /// Write file data.
    fn write(&mut self, ino: u32, offset: u64, data: &[u8]) -> Result<usize, Errno> {
        let _ = (ino, offset, data);
        Err(Errno::EROFS)
    }

    /// Flush the whole filesystem and the block device.
    fn sync(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    /// Flush one open inode and the block device.
    ///
    /// The default keeps the whole-filesystem behaviour for adapters that cannot flush an
    /// individual inode.
    fn fsync(&mut self, ino: u32) -> Result<(), Errno> {
        let _ = ino;
        self.sync()
    }
}

struct OpenState {
    ino: u32,
    writer: bool,
    dir_cookie: u64,
}

/// Count descriptions, not duplicate handles. The provider serializes the
/// writer check and increment against grant creation for this inode.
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

/// A stateful read-only filesystem handler.
pub struct FsHandler<F: FileSystem> {
    fs: F,
    opens: OpenTable<OpenState>,
    pending: Option<(u64, Vec<u8>)>,
    now: fn() -> i64,
    /// Live open-description pins per inode.
    refs: BTreeMap<u32, InodePins>,
    /// Provider live-node reference per pinned inode; retired with the last pin.
    live: BTreeMap<u32, u64>,
    /// Per-instance incarnation counter; never zero and never wraps.
    next_incarnation: u32,
    /// `OPEN_NODE` binding; tests replace it with a fake.
    mint: NodeMint,
    /// Live managed backings mapped to (pinned inode, exact lease token).
    backings: BTreeMap<u64, (u32, u64)>,
    /// Current backing id and published sequence for each live inode.
    lease: BTreeMap<u32, (u64, u64)>,
    /// Reused by the serialized filesystem pager. Only the valid body
    /// returned by the filesystem is sent to the kernel.
    pager_buffer: Vec<u8>,
    /// Owner-only provider control from `FILE_BACKING_CTL REGISTER`; `NONE` in host tests.
    ctl: Handle,
}

impl<F: FileSystem> FsHandler<F> {
    /// Create a handler over `fs` with a zero clock.
    pub fn new(fs: F) -> Self {
        Self::with_clock(fs, || 0)
    }

    /// Create a handler over `fs` with an explicit wall clock.
    pub fn with_clock(fs: F, now: fn() -> i64) -> Self {
        Self {
            fs,
            opens: OpenTable::new(),
            pending: None,
            now,
            refs: BTreeMap::new(),
            live: BTreeMap::new(),
            next_incarnation: 1,
            mint: sys_node_mint,
            backings: BTreeMap::new(),
            lease: BTreeMap::new(),
            pager_buffer: Vec::new(),
            ctl: Handle::NONE,
        }
    }

    /// Attach the provider control returned by `FILE_BACKING_CTL REGISTER`.
    pub fn set_provider_ctl(&mut self, ctl: Handle) {
        self.ctl = ctl;
    }

    fn clock(&self) -> i64 {
        (self.now)()
    }

    /// Pin one live inode for an open description.
    fn reference(&mut self, ino: u32, writer: bool) -> Result<(), Errno> {
        let pins = self.refs.entry(ino).or_default();
        pins.total = pins.total.checked_add(1).ok_or(Errno::EMFILE)?;
        pins.writers += u32::from(writer);
        Ok(())
    }

    fn check_write(&self, ino: u32) -> Result<(), Errno> {
        if let Some(&(backing, _)) = self.lease.get(&ino) {
            provider::check_write(self.ctl, backing)?;
        }
        Ok(())
    }

    /// Mint or reuse the live-node reference for `ino`.
    ///
    /// The reference is `(incarnation << 32) | ino`; the per-instance incarnation is allocated
    /// on the first pin of a live node and retired with the last pin. A reused inode therefore
    /// receives a different reference, while hard links and renames of one live node keep it.
    fn live_reference(&mut self, ino: u32) -> Result<u64, Errno> {
        if let Some(reference) = self.live.get(&ino) {
            return Ok(*reference);
        }
        let incarnation = if self.next_incarnation == 0 {
            1
        } else {
            self.next_incarnation
        };
        self.next_incarnation = incarnation.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        let reference = (u64::from(incarnation) << 32) | u64::from(ino);
        self.live.insert(ino, reference);
        Ok(reference)
    }

    /// Drop one open-description pin; the last one retires a zero-link inode.
    fn dereference(&mut self, ino: u32, writer: bool) {
        let Some(pins) = self.refs.get_mut(&ino) else {
            return;
        };
        pins.writers -= u32::from(writer);
        if pins.total > 1 {
            pins.total -= 1;
            return;
        }
        self.refs.remove(&ino);
        self.retire(ino);
    }

    /// Free a namespace-removed inode when no open description still references it.
    fn release_if_unreferenced(&mut self, ino: u32) {
        if !self.refs.contains_key(&ino) {
            self.retire(ino);
        } else if let Some(&(backing, _)) = self.lease.get(&ino)
            && self.fs.is_unlinked(ino).unwrap_or(true)
        {
            // Namespace mutation already committed. Keep the pin through
            // FILE_RELEASE, including when a mapping outlives the last link.
            let _ = provider::forget(self.ctl, backing);
        }
    }

    /// Retire the live reference, and the inode too when it has no links left.
    fn retire(&mut self, ino: u32) {
        if self.fs.is_unlinked(ino).unwrap_or(false) {
            let _ = self.fs.inactive(ino);
        }
        self.live.remove(&ino);
    }

    /// Record the kernel file id and path of the next `OPEN`.
    ///
    /// `raven-scheme` does not pass the kernel file id to the handler, so the
    /// server loop and host tests set this before dispatch.
    pub fn expect_open(&mut self, file_id: u64, path: &[u8]) {
        self.pending = Some((file_id, path.to_vec()));
    }

    /// Resolve/open one path with already-captured bytes.
    fn open_path(
        &mut self,
        file_id: u64,
        path: &[u8],
        flags: OpenFlags,
        mode: u32,
        ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let mutating = flags.writable() || flags.create() || flags.truncate() || flags.append();
        if mutating && self.fs.is_read_only() {
            return Err(Errno::EROFS.into());
        }
        if self.opens.len() >= MAX_OPEN_FILES {
            return Err(Errno::EMFILE.into());
        }
        let ino = if flags.create() {
            let mode = raven_abi::types::umask::open_create_mode(mode, ctx.credentials.umask);
            let mode = u16::try_from(mode & 0o7777).map_err(|_| Errno::EINVAL)?;
            self.fs.create_file(
                path,
                mode,
                ctx.credentials.euid,
                ctx.credentials.egid,
                flags.exclusive(),
            )?
        } else {
            self.check_traverse(path, &ctx.credentials)?;
            self.fs.resolve(path)?
        };
        let stat = self.fs.stat(ino)?;
        if flags.executable()
            && (stat.mode & S_IFMT != S_IFREG
                || !ctx
                    .credentials
                    .can_exec((stat.mode & 0o7777) as u16, stat.uid, stat.gid))
        {
            return Err(Errno::EACCES.into());
        }
        if flags.directory() && stat.mode & S_IFMT != S_IFDIR {
            return Err(Errno::ENOTDIR.into());
        }
        let mut want = 0;
        if flags.readable() {
            want |= ACCESS_READ;
        }
        if flags.writable() || flags.truncate() {
            want |= ACCESS_WRITE;
        }
        if stat.mode & S_IFMT == S_IFDIR && flags.readable() {
            want |= ACCESS_EXEC;
        }
        if !ctx
            .credentials
            .permitted((stat.mode & 0o7777) as u16, stat.uid, stat.gid, want)
        {
            return Err(Errno::EACCES.into());
        }
        // Match OpenFinal: validate type and authenticated access before any
        // destructive action, including a backing resize transaction.
        if flags.writable() || flags.truncate() {
            self.check_write(ino)?;
        }
        if flags.truncate() {
            self.truncate_with_backing(ino, 0)?;
        }
        let cursor = if flags.append() && !flags.truncate() {
            stat.size
        } else {
            0
        };
        self.reference(ino, flags.writable())?;
        if let Err(error) = self.opens.insert_with_id(
            file_id,
            OpenState {
                ino,
                writer: flags.writable(),
                dir_cookie: 0,
            },
            flags,
        ) {
            self.dereference(ino, flags.writable());
            return Err(error.into());
        }
        if let Some(open) = self.opens.get_mut(file_id) {
            open.set_cursor(cursor);
        }
        Ok(Opened::File(file_id))
    }

    fn status(&self, response: &mut [u8], status: i32) -> HandlerResult<usize> {
        CallResponse::Status(status)
            .encode(response)
            .map_err(|_| Errno::EPROTO.into())
    }

    /// Apply or report the open description's append flag.
    ///
    /// FreeBSD `vn_write` reads `IO_APPEND` from the file object at write time; the server's
    /// open-file description is that object, so the flag lives here and is shared by `DUP`.
    fn append_call(
        &mut self,
        file: u64,
        op: u16,
        request: &[u8],
        response: &mut [u8],
    ) -> HandlerResult<usize> {
        let flags = u32::from_le_bytes([request[4], request[5], request[6], request[7]]);
        let arg0 = u32::from_le_bytes([request[8], request[9], request[10], request[11]]);
        let arg1 = u32::from_le_bytes([request[12], request[13], request[14], request[15]]);
        if arg0 != 0 || arg1 != 0 || flags & !1 != 0 {
            return self.status(response, -i32::from(Errno::EINVAL.0));
        }
        if op == OP_GET_APPEND {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            if response.len() < 8 {
                return Err(Errno::EPROTO.into());
            }
            let append = open.flags.append() as u32;
            response[..4].copy_from_slice(&0i32.to_le_bytes());
            response[4..8].copy_from_slice(&append.to_le_bytes());
            return Ok(8);
        }
        let open = self.opens.get_mut(file).ok_or(Errno::EBADF)?;
        let wire = open.flags.to_wire() & !WIRE_OPEN_APPEND;
        let wire = if flags & 1 != 0 {
            wire | WIRE_OPEN_APPEND
        } else {
            wire
        };
        open.flags = OpenFlags::from_wire(wire).map_err(|_| Errno::EINVAL)?;
        self.status(response, 0)
    }

    fn check_traverse(&mut self, path: &[u8], creds: &Credentials) -> Result<(), Errno> {
        let absolute = path.first() == Some(&b'/');
        let mut prefix = Vec::new();
        if absolute {
            prefix.push(b'/');
        }
        for component in path
            .split(|byte| *byte == b'/')
            .filter(|part| !part.is_empty())
        {
            if !prefix.is_empty() && prefix.last() != Some(&b'/') {
                prefix.push(b'/');
            }
            prefix.extend_from_slice(component);
            let ino = self.fs.resolve(&prefix)?;
            let stat = self.fs.stat(ino)?;
            if stat.mode & S_IFMT == S_IFDIR
                && !creds.permitted((stat.mode & 0o7777) as u16, stat.uid, stat.gid, ACCESS_EXEC)
            {
                return Err(Errno::EACCES);
            }
        }
        Ok(())
    }

    fn result(&self, response: &mut [u8], result: Result<(), Errno>) -> HandlerResult<usize> {
        match result {
            Ok(()) => self.status(response, 0),
            Err(error) => self.status(response, -i32::from(error.0)),
        }
    }
}

fn parent_path(path: &[u8]) -> &[u8] {
    let trimmed = path.strip_suffix(b"/").unwrap_or(path);
    match trimmed.iter().rposition(|byte| *byte == b'/') {
        Some(index) if index > 0 => &trimmed[..index],
        _ => b"/",
    }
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

impl<F: FileSystem> FsHandler<F> {
    fn node_header(response: &mut [u8], reply: FsNodeReply) -> HandlerResult<usize> {
        let mut header = [0u8; 64];
        let length = reply.encode(&mut header).map_err(|_| Errno::EPROTO)?;
        if response.len() < length {
            return Err(Errno::EINVAL.into());
        }
        response[..length].copy_from_slice(&header[..length]);
        Ok(length)
    }

    #[allow(clippy::too_many_arguments)] // The OPEN sidecar carries the parent, flags and mode.
    fn open_final_node(
        &mut self,
        parent: u32,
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
        if self.fs.is_read_only()
            && (flags.writable() || flags.create() || flags.truncate() || flags.append())
        {
            return Err(Errno::EROFS);
        }
        let existing = self.fs.lookup_child(parent, name);
        let (ino, created) = match existing {
            Ok(ino) => {
                if expected != EXPECT_MISSING && expected != u64::from(ino) {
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
                    self.truncate_with_backing(ino, 0)?;
                }
                (u64::from(ino), false)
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
                let ino = self.fs.create_file_at(
                    parent,
                    name,
                    mode,
                    creds.euid,
                    creds.egid,
                    flags.exclusive(),
                )?;
                (u64::from(ino), true)
            }
            Err(error) => return Err(error),
        };
        let _ = created;
        let ino32 = u32::try_from(ino).map_err(|_| Errno::EOVERFLOW)?;
        let stat = self.fs.stat(ino32)?;
        let kind = dt(stat.mode);
        let file_id = self.opens.insert(
            OpenState {
                ino: ino32,
                writer: flags.writable(),
                dir_cookie: 0,
            },
            flags,
        )?;
        if let Err(error) = self.reference(ino32, flags.writable()) {
            let _ = self.opens.close(file_id);
            return Err(error);
        }
        let access = flags.access_wire();
        let attach = match (self.mint)(file_id, access) {
            Ok(handle) => handle,
            Err(error) => {
                let _ = self.opens.close(file_id);
                self.dereference(ino32, flags.writable());
                return Err(error);
            }
        };
        Ok((ino, kind, attach))
    }
}

impl<F: FileSystem> FsHandler<F> {
    fn call_with_credentials(
        &mut self,
        file: u64,
        request: &[u8],
        response: &mut [u8],
        credentials: &Credentials,
    ) -> HandlerResult<usize> {
        self.opens.get(file).ok_or(Errno::EBADF)?;
        let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
        match decoded.call {
            Call::Readlink { path } => {
                if let Err(error) = self.check_traverse(parent_path(path), credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let ino = match self.fs.resolve_nofollow(path) {
                    Ok(ino) => ino,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                let mut target = [0u8; MAX_PATH + 1];
                let length = match self.fs.readlink(ino, &mut target) {
                    Ok(length) => length,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                if length == 0 || length > MAX_PATH {
                    return self.status(response, -i32::from(Errno::ENAMETOOLONG.0));
                }
                CallResponse::Readlink {
                    status: 0,
                    target: &target[..length],
                }
                .encode(response)
                .map_err(|_| Errno::EPROTO.into())
            }
            Call::Statfs => CallResponse::StatFs {
                status: 0,
                statfs: self.fs.statfs(),
            }
            .encode(response)
            .map_err(|_| Errno::EPROTO.into()),
            Call::Lstat { path } => {
                if let Err(error) = self.check_traverse(parent_path(path), credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let ino = match self.fs.resolve_nofollow(path) {
                    Ok(ino) => ino,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                let stat = match self.fs.stat(ino) {
                    Ok(stat) => stat,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                CallResponse::Stat { status: 0, stat }
                    .encode(response)
                    .map_err(|_| Errno::EPROTO.into())
            }
            Call::Sync => {
                let ino = self.opens.get(file).ok_or(Errno::EBADF)?.file.ino;
                let result = self.fs.fsync(ino);
                self.result(response, result)
            }
            Call::Mkdir { mode, path } => {
                let mode = u16::try_from((mode & 0o7777) & !credentials.umask)
                    .map_err(|_| Errno::EINVAL)?;
                let result = self
                    .fs
                    .mkdir(path, mode, credentials.euid, credentials.egid);
                self.result(response, result)
            }
            Call::Unlink { path } => {
                let result = self.fs.unlink(path);
                if let Ok(ino) = result {
                    self.release_if_unreferenced(ino);
                }
                self.result(response, result.map(|_| ()))
            }
            Call::Rmdir { path } => {
                let result = self.fs.rmdir(path);
                if let Ok(ino) = result {
                    self.release_if_unreferenced(ino);
                }
                self.result(response, result.map(|_| ()))
            }
            Call::Rename { from, to } => {
                let result = self.fs.rename(from, to);
                if let Ok(Some(ino)) = result {
                    self.release_if_unreferenced(ino);
                }
                self.result(response, result.map(|_| ()))
            }
            Call::Truncate { size } => {
                let (ino, flags) = {
                    let open = self.opens.get(file).ok_or(Errno::EBADF)?;
                    (open.file.ino, open.flags)
                };
                if !flags.writable() {
                    return self.status(response, -i32::from(Errno::EBADF.0));
                }
                let result = self.truncate_with_backing(ino, size);
                if result.is_ok()
                    && let Some(open) = self.opens.get_mut(file)
                    && open.cursor() > size
                {
                    open.set_cursor(size);
                }
                self.result(response, result)
            }
            Call::Fallocate { offset, len } => {
                let (ino, flags) = {
                    let open = self.opens.get(file).ok_or(Errno::EBADF)?;
                    (open.file.ino, open.flags)
                };
                if !flags.writable() {
                    return self.status(response, -i32::from(Errno::EBADF.0));
                }
                let result = self.fallocate_with_backing(ino, offset, len);
                self.result(response, result)
            }
            Call::Symlink { path, target } => {
                let result = self
                    .fs
                    .symlink(path, target, credentials.euid, credentials.egid);
                self.result(response, result)
            }
            Call::Chmod { mode, path } => {
                let mode = u16::try_from(mode & 0o7777).map_err(|_| Errno::EINVAL)?;
                let ino = match self.fs.resolve(path) {
                    Ok(ino) => ino,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                let stat = match self.fs.stat(ino) {
                    Ok(stat) => stat,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                if !credentials.is_root() && credentials.euid != stat.uid {
                    return self.status(response, -i32::from(Errno::EPERM.0));
                }
                let result =
                    provider::change_exec_metadata(self.ctl, self.lease.get(&ino).copied(), || {
                        self.fs.chmod_ino(ino, mode)
                    });
                self.result(response, result)
            }
            Call::Link { path, target } => {
                if let Err(error) = self.check_traverse(parent_path(path), credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let result = self.fs.link(path, target);
                self.result(response, result)
            }
            Call::Chown { uid, gid, path } | Call::Lchown { uid, gid, path } => {
                let follow = matches!(decoded.call, Call::Chown { .. });
                if let Err(error) = self.check_traverse(path, credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let ino = match if follow {
                    self.fs.resolve(path)
                } else {
                    self.fs.resolve_nofollow(path)
                } {
                    Ok(ino) => ino,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                let stat = match self.fs.stat(ino) {
                    Ok(stat) => stat,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                if let Err(error) = check_chown(credentials, &stat, uid, gid) {
                    return self.status(response, -i32::from(error.0));
                }
                let result =
                    provider::change_exec_metadata(self.ctl, self.lease.get(&ino).copied(), || {
                        self.fs.chown_ino(ino, uid, gid)
                    });
                self.result(response, result)
            }
            Call::Fchown { uid, gid } => {
                let ino = self.opens.get(file).ok_or(Errno::EBADF)?.file.ino;
                let stat = match self.fs.stat(ino) {
                    Ok(stat) => stat,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                if let Err(error) = check_chown(credentials, &stat, uid, gid) {
                    return self.status(response, -i32::from(error.0));
                }
                let result =
                    provider::change_exec_metadata(self.ctl, self.lease.get(&ino).copied(), || {
                        self.fs.fchown(ino, uid, gid)
                    });
                self.result(response, result)
            }
            Call::Mkfifo { mode, path } => {
                let mode = u16::try_from((mode & 0o7777) & !credentials.umask)
                    .map_err(|_| Errno::EINVAL)?;
                if let Err(error) = self.check_traverse(parent_path(path), credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let result = self
                    .fs
                    .mkfifo(path, mode, credentials.euid, credentials.egid);
                self.result(response, result)
            }
            Call::Mknod { mode, dev, path } => {
                let mode = u16::try_from((mode & (0o170000 | 0o7777)) & !credentials.umask)
                    .map_err(|_| Errno::EINVAL)?;
                if let Err(error) = self.check_traverse(parent_path(path), credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let result = self
                    .fs
                    .mknod(path, mode, dev, credentials.euid, credentials.egid);
                self.result(response, result)
            }
            Call::Utimens {
                path,
                atime,
                mtime,
                follow,
            } => {
                if let Err(error) = self.check_traverse(path, credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let ino = match if follow {
                    self.fs.resolve(path)
                } else {
                    self.fs.resolve_nofollow(path)
                } {
                    Ok(ino) => ino,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                let stat = match self.fs.stat(ino) {
                    Ok(stat) => stat,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                let explicit = matches!(atime, SetTime::Set(_)) || matches!(mtime, SetTime::Set(_));
                if let Err(error) = check_utimens(credentials, &stat, explicit) {
                    return self.status(response, -i32::from(error.0));
                }
                let clock = self.clock();
                let atime = match atime {
                    SetTime::Set(seconds) => Some(seconds),
                    SetTime::Now => Some(clock),
                    SetTime::Omit => None,
                };
                let mtime = match mtime {
                    SetTime::Set(seconds) => Some(seconds),
                    SetTime::Now => Some(clock),
                    SetTime::Omit => None,
                };
                let result = self.fs.utimens(path, atime, mtime, follow);
                self.result(response, result)
            }
            Call::Statvfs => {
                let statvfs: StatVfs = self.fs.statfs().into();
                CallResponse::StatVfs { status: 0, statvfs }
                    .encode(response)
                    .map_err(|_| Errno::EPROTO.into())
            }
            Call::Mount { .. } | Call::Umount { .. } | Call::Mmap { .. } | Call::GetCwd => {
                self.status(response, -i32::from(Errno::EINVAL.0))
            }
            Call::Access { mode, path } => {
                if let Err(error) = self.check_traverse(path, credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let ino = match self.fs.resolve(path) {
                    Ok(ino) => ino,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                let stat = match self.fs.stat(ino) {
                    Ok(stat) => stat,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                let allowed = credentials.permitted_real(
                    (stat.mode & 0o7777) as u16,
                    stat.uid,
                    stat.gid,
                    mode as u16,
                );
                self.status(
                    response,
                    if allowed {
                        0
                    } else {
                        -i32::from(Errno::EACCES.0)
                    },
                )
            }
        }
    }
}

impl<F: FileSystem> FsHandler<F> {
    /// Copy resident backing bytes first, then raw-read the uncovered gaps.
    fn read_with_resident(
        &mut self,
        ino: u32,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, Errno> {
        let Some((backing, seq)) = self.lease.get(&ino).copied() else {
            return self.fs.read(ino, offset, buffer);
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
                    // The index retired this id while its exact release is
                    // still queued. Keep its incarnation pin in `backings`.
                    self.lease.remove(&ino);
                    return self.fs.read(ino, pos, target).map(|n| done + n);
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
                let read = self.fs.read_pager(ino, pos, slice)?;
                done = done.saturating_add(read);
                pos = pos.saturating_add(read as u64);
                if read < want {
                    break;
                }
            } else {
                let slice = buffer.get_mut(done..).ok_or(Errno::EINVAL)?;
                let read = self.fs.read_pager(ino, pos, slice)?;
                done = done.saturating_add(read);
                break;
            }
        }
        Ok(done)
    }

    /// The serialized provider cannot mint another backing during this
    /// operation. Only an already retired id allows a raw mutation.
    fn begin_mutation(
        &mut self,
        ino: u32,
        kind: u32,
        first: u64,
        end: u64,
        data: &[u8],
    ) -> Result<Option<(u64, u64)>, Errno> {
        let Some((backing, seq)) = self.lease.get(&ino).copied() else {
            return Ok(None);
        };
        match provider::begin(self.ctl, kind, backing, seq, first, end, data) {
            Err(Errno::ENOENT) => {
                self.lease.remove(&ino);
                Ok(None)
            }
            result => result.map(|token| Some((backing, token))),
        }
    }

    fn committed_size(&mut self, ino: u32, token: u64) -> Result<u64, Errno> {
        match self.fs.stat(ino) {
            Ok(stat) => Ok(stat.size),
            Err(error) => {
                let _ = provider::finish(self.ctl, provider::TX_POISON, token, 0, 0);
                Err(error)
            }
        }
    }

    fn failed_mutation(&self, token: u64, error: Errno) -> Result<(), Errno> {
        // A failed device write, journal commit or undo may have changed
        // storage. An uncertain result cannot re-admit the old generation.
        let outcome = if error == Errno::EIO {
            provider::TX_POISON
        } else {
            provider::TX_ABORT
        };
        provider::finish(self.ctl, outcome, token, 0, 0).map(|_| ())
    }

    /// Route an ordinary write through the live backing transaction when one exists.
    fn write_with_backing(&mut self, ino: u32, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        if buffer.is_empty() {
            return self.fs.write(ino, offset, buffer);
        };
        let end = offset
            .checked_add(u64::try_from(buffer.len()).map_err(|_| Errno::EOVERFLOW)?)
            .ok_or(Errno::EOVERFLOW)?;
        let Some((backing, token)) =
            self.begin_mutation(ino, provider::TX_WRITE, offset, end, buffer)?
        else {
            return self.fs.write(ino, offset, buffer);
        };
        match self.fs.write(ino, offset, buffer) {
            Ok(written) => {
                let size = self.committed_size(ino, token)?;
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
                self.failed_mutation(token, error)?;
                Err(error)
            }
        }
    }

    /// Route a truncate through the live backing resize transaction when one exists.
    fn truncate_with_backing(&mut self, ino: u32, size: u64) -> Result<(), Errno> {
        let Some((backing, token)) = self.begin_mutation(ino, provider::TX_RESIZE, 0, size, &[])?
        else {
            return self.fs.truncate(ino, size);
        };
        match self.fs.truncate(ino, size) {
            Ok(()) => {
                let seq = provider::finish(self.ctl, provider::TX_COMMIT, token, size, 0)?;
                self.lease.insert(ino, (backing, seq));
                Ok(())
            }
            Err(error) => {
                self.failed_mutation(token, error)?;
                Err(error)
            }
        }
    }

    /// Route a fallocate through the live backing resize transaction when one exists.
    fn fallocate_with_backing(&mut self, ino: u32, offset: u64, len: u64) -> Result<(), Errno> {
        let end = offset.checked_add(len).ok_or(Errno::EOVERFLOW)?;
        let Some((backing, token)) =
            self.begin_mutation(ino, provider::TX_RESIZE, offset, end, &[])?
        else {
            return self.fs.fallocate(ino, offset, len);
        };
        match self.fs.fallocate(ino, offset, len) {
            Ok(()) => {
                let size = self.committed_size(ino, token)?;
                let seq = provider::finish(self.ctl, provider::TX_COMMIT, token, size, 0)?;
                self.lease.insert(ino, (backing, seq));
                Ok(())
            }
            Err(error) => {
                self.failed_mutation(token, error)?;
                Err(error)
            }
        }
    }
}

impl<F: FileSystem> Handler for FsHandler<F> {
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
                let ino = self.fs.root();
                let stat = self.fs.stat(ino)?;
                let reply = FsNodeReply {
                    kind: dt(stat.mode),
                    flags: 0,
                    reference: u64::from(ino),
                    cookie: 0,
                    length: 0,
                };
                Ok(FsNodeOut::plain(Self::node_header(response, reply)?))
            }
            FsNode::Child {
                dir_ref,
                need_link,
                name,
            } => {
                let dir = u32::try_from(dir_ref).map_err(|_| Errno::EBADF)?;
                let dir_stat = self.fs.stat(dir)?;
                if !ctx.credentials.permitted(
                    (dir_stat.mode & 0o7777) as u16,
                    dir_stat.uid,
                    dir_stat.gid,
                    ACCESS_EXEC,
                ) {
                    return Err(Errno::EACCES.into());
                }
                let ino = self.fs.lookup_child(dir, name)?;
                let stat = self.fs.stat(ino)?;
                let kind = dt(stat.mode);
                let mut reply = FsNodeReply {
                    kind,
                    flags: 0,
                    reference: u64::from(ino),
                    cookie: 0,
                    length: 0,
                };
                let mut written = Self::node_header(response, reply)?;
                if need_link && kind == u16::from(DT_LNK) {
                    let length = self.fs.readlink(ino, &mut response[HEADER..])?;
                    reply.flags |= FSNODE_FLAG_LINK;
                    reply.length = u32::try_from(length).map_err(|_| Errno::EOVERFLOW)?;
                    written = Self::node_header(response, reply)?;
                }
                Ok(FsNodeOut::plain(written + reply.length as usize))
            }
            FsNode::Parent { dir_ref } => {
                let ino = self
                    .fs
                    .parent_of(u32::try_from(dir_ref).map_err(|_| Errno::EBADF)?)?;
                let stat = self.fs.stat(ino)?;
                let reply = FsNodeReply {
                    kind: dt(stat.mode),
                    flags: 0,
                    reference: u64::from(ino),
                    cookie: 0,
                    length: 0,
                };
                Ok(FsNodeOut::plain(Self::node_header(response, reply)?))
            }
            FsNode::DirRead {
                dir_ref,
                cookie,
                cap,
            } => {
                let dir = u32::try_from(dir_ref).map_err(|_| Errno::EBADF)?;
                let capacity = usize::try_from(cap)
                    .map_err(|_| Errno::EINVAL)?
                    .min(response.len().saturating_sub(HEADER));
                let (written, next) =
                    self.fs
                        .readdir(dir, cookie, &mut response[HEADER..HEADER + capacity])?;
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
                let parent = u32::try_from(parent).map_err(|_| Errno::EBADF)?;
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
                let reference = if kind == u16::from(DT_DIR) {
                    ino
                } else {
                    self.live_reference(u32::try_from(ino).map_err(|_| Errno::EOVERFLOW)?)?
                };
                let reply = FsNodeReply {
                    kind,
                    flags: FSNODE_FLAG_OFD,
                    reference,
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
                let parent = u32::try_from(parent).map_err(|_| Errno::EBADF)?;
                let root_ref = u32::try_from(root).map_err(|_| Errno::EBADF)?;
                if root != 0 && !self.fs.under_root(root_ref, parent)? {
                    return Err(Errno::EACCES.into());
                }
                let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
                // A link/create first operand is the new name and is expected to be absent;
                // every other PATH_FINAL operation pins an existing final entry.
                let create = matches!(
                    decoded.call,
                    Call::Link { .. }
                        | Call::Mkdir { .. }
                        | Call::Symlink { .. }
                        | Call::Mkfifo { .. }
                        | Call::Mknod { .. }
                );
                let (ino, stat) = if create {
                    (0u32, Stat::default())
                } else {
                    let ino = self.fs.lookup_child(parent, name)?;
                    if expected != EXPECT_MISSING && expected != u64::from(ino) {
                        return Err(Errno::ESTALE.into());
                    }
                    let stat = self.fs.stat(ino)?;
                    (ino, stat)
                };
                let mut kind = dt(stat.mode);
                let mut reference = u64::from(ino);
                let reply = match decoded.call {
                    Call::Lstat { .. } => CallResponse::Stat { status: 0, stat },
                    Call::Rename { .. } => {
                        if second_parent == 0 || second_name.is_empty() {
                            return Err(Errno::ENOSYS.into());
                        }
                        let to_parent = u32::try_from(second_parent).map_err(|_| Errno::EBADF)?;
                        if root != 0 && !self.fs.under_root(root_ref, to_parent)? {
                            return Err(Errno::EACCES.into());
                        }
                        let dest = self.fs.lookup_child(to_parent, second_name);
                        let dest_ino = match dest {
                            Ok(dest_ino) => {
                                if second == EXPECT_MISSING || second != u64::from(dest_ino) {
                                    return Err(Errno::ESTALE.into());
                                }
                                Some(dest_ino)
                            }
                            Err(Errno::ENOENT) if second == EXPECT_MISSING => None,
                            Err(Errno::ENOENT) => return Err(Errno::ESTALE.into()),
                            Err(error) => return Err(error.into()),
                        };
                        let from_parent_stat = self.fs.stat(parent)?;
                        let to_parent_stat = self.fs.stat(to_parent)?;
                        for parent_stat in [&from_parent_stat, &to_parent_stat] {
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
                            (from_parent_stat.mode & 0o7777) as u16,
                            stat.uid,
                        ) {
                            return Err(Errno::EPERM.into());
                        }
                        if let Some(dest_ino) = dest_ino {
                            let dest_stat = self.fs.stat(dest_ino)?;
                            if !ctx.credentials.sticky_delete_allowed(
                                (to_parent_stat.mode & 0o7777) as u16,
                                dest_stat.uid,
                            ) {
                                return Err(Errno::EPERM.into());
                            }
                        }
                        self.fs.rename_at(parent, name, to_parent, second_name)?;
                        if let Some(dest_ino) = dest_ino {
                            self.release_if_unreferenced(dest_ino);
                        }
                        CallResponse::Status(0)
                    }
                    Call::Link { .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        if second == EXPECT_MISSING {
                            return Err(Errno::EINVAL.into());
                        }
                        let target = u32::try_from(second).map_err(|_| Errno::EBADF)?;
                        if root != 0 && !self.fs.under_root(root_ref, target)? {
                            return Err(Errno::EACCES.into());
                        }
                        let target_stat = self.fs.stat(target)?;
                        if target_stat.mode & S_IFMT == S_IFDIR {
                            return Err(Errno::EPERM.into());
                        }
                        kind = dt(target_stat.mode);
                        reference = second;
                        let parent_stat = self.fs.stat(parent)?;
                        if !ctx.credentials.permitted(
                            (parent_stat.mode & 0o7777) as u16,
                            parent_stat.uid,
                            parent_stat.gid,
                            ACCESS_WRITE | ACCESS_EXEC,
                        ) {
                            return Err(Errno::EACCES.into());
                        }
                        self.fs.link_at(parent, name, target)?;
                        CallResponse::Status(0)
                    }
                    Call::Mkdir { mode, .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        let parent_stat = self.fs.stat(parent)?;
                        if !ctx.credentials.permitted(
                            (parent_stat.mode & 0o7777) as u16,
                            parent_stat.uid,
                            parent_stat.gid,
                            ACCESS_WRITE | ACCESS_EXEC,
                        ) {
                            return Err(Errno::EACCES.into());
                        }
                        let mode = u16::try_from((mode & 0o7777) & !ctx.credentials.umask)
                            .map_err(|_| Errno::EINVAL)?;
                        self.fs.mkdir_at(
                            parent,
                            name,
                            mode,
                            ctx.credentials.euid,
                            ctx.credentials.egid,
                        )?;
                        kind = u16::from(DT_DIR);
                        CallResponse::Status(0)
                    }
                    Call::Symlink { target, .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        let parent_stat = self.fs.stat(parent)?;
                        if !ctx.credentials.permitted(
                            (parent_stat.mode & 0o7777) as u16,
                            parent_stat.uid,
                            parent_stat.gid,
                            ACCESS_WRITE | ACCESS_EXEC,
                        ) {
                            return Err(Errno::EACCES.into());
                        }
                        self.fs.symlink_at(
                            parent,
                            name,
                            target,
                            ctx.credentials.euid,
                            ctx.credentials.egid,
                        )?;
                        kind = u16::from(DT_LNK);
                        CallResponse::Status(0)
                    }
                    Call::Readlink { .. } => {
                        let mut target = [0u8; 4096];
                        let length = self.fs.readlink(ino, &mut target)?;
                        let nested = CallResponse::Readlink {
                            status: 0,
                            target: &target[..length],
                        }
                        .encode(&mut response[36..])
                        .map_err(|_| Errno::EPROTO)?;
                        let header = FsNodeReply {
                            kind,
                            flags: 0,
                            reference,
                            cookie: 0,
                            length: u32::try_from(nested).map_err(|_| Errno::EOVERFLOW)?,
                        };
                        let written = Self::node_header(response, header)?;
                        return Ok(FsNodeOut::plain(written + nested));
                    }
                    Call::Mkfifo { mode, .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        let parent_stat = self.fs.stat(parent)?;
                        if !ctx.credentials.permitted(
                            (parent_stat.mode & 0o7777) as u16,
                            parent_stat.uid,
                            parent_stat.gid,
                            ACCESS_WRITE | ACCESS_EXEC,
                        ) {
                            return Err(Errno::EACCES.into());
                        }
                        let mode = u16::try_from((mode & 0o7777) & !ctx.credentials.umask)
                            .map_err(|_| Errno::EINVAL)?;
                        self.fs.mkfifo_at(
                            parent,
                            name,
                            mode,
                            ctx.credentials.euid,
                            ctx.credentials.egid,
                        )?;
                        kind = u16::from(DT_FIFO);
                        CallResponse::Status(0)
                    }
                    Call::Mknod { mode, dev, .. } => {
                        if expected != EXPECT_MISSING {
                            return Err(Errno::EEXIST.into());
                        }
                        let parent_stat = self.fs.stat(parent)?;
                        if !ctx.credentials.permitted(
                            (parent_stat.mode & 0o7777) as u16,
                            parent_stat.uid,
                            parent_stat.gid,
                            ACCESS_WRITE | ACCESS_EXEC,
                        ) {
                            return Err(Errno::EACCES.into());
                        }
                        let mode =
                            u16::try_from(mode & (S_IFMT | 0o7777)).map_err(|_| Errno::EINVAL)?;
                        self.fs.mknod_at(
                            parent,
                            name,
                            mode,
                            dev,
                            ctx.credentials.euid,
                            ctx.credentials.egid,
                        )?;
                        kind = dt(u32::from(mode));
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
                            || self.fs.chmod_ino(ino, mode),
                        )?;
                        CallResponse::Status(0)
                    }
                    Call::Chown { uid, gid, .. } | Call::Lchown { uid, gid, .. } => {
                        check_chown(&ctx.credentials, &stat, uid, gid)?;
                        provider::change_exec_metadata(
                            self.ctl,
                            self.lease.get(&ino).copied(),
                            || self.fs.chown_ino(ino, uid, gid),
                        )?;
                        CallResponse::Status(0)
                    }
                    Call::Utimens { atime, mtime, .. } => {
                        let explicit =
                            matches!(atime, SetTime::Set(_)) || matches!(mtime, SetTime::Set(_));
                        check_utimens(&ctx.credentials, &stat, explicit)?;
                        let clock = self.clock();
                        let atime = match atime {
                            SetTime::Set(seconds) => Some(seconds),
                            SetTime::Now => Some(clock),
                            SetTime::Omit => None,
                        };
                        let mtime = match mtime {
                            SetTime::Set(seconds) => Some(seconds),
                            SetTime::Now => Some(clock),
                            SetTime::Omit => None,
                        };
                        self.fs.utimens_ino(ino, atime, mtime)?;
                        CallResponse::Status(0)
                    }
                    Call::Unlink { .. } | Call::Rmdir { .. } => {
                        let parent_stat = self.fs.stat(parent)?;
                        if !ctx.credentials.permitted(
                            (parent_stat.mode & 0o7777) as u16,
                            parent_stat.uid,
                            parent_stat.gid,
                            ACCESS_WRITE | ACCESS_EXEC,
                        ) {
                            return Err(Errno::EACCES.into());
                        }
                        let is_dir = stat.mode & S_IFMT == S_IFDIR;
                        if matches!(decoded.call, Call::Unlink { .. }) && is_dir {
                            return Err(Errno::EPERM.into());
                        }
                        if matches!(decoded.call, Call::Rmdir { .. }) && !is_dir {
                            return Err(Errno::ENOTDIR.into());
                        }
                        match decoded.call {
                            Call::Unlink { .. } => self.fs.unlink_at(parent, name)?,
                            Call::Rmdir { .. } => self.fs.rmdir_at(parent, name)?,
                            _ => unreachable!(),
                        }
                        self.release_if_unreferenced(ino);
                        CallResponse::Status(0)
                    }
                    _ => return Err(Errno::ENOSYS.into()),
                };
                let length = reply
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
        if expected.as_slice() != path.as_bytes() {
            return Err(Errno::EINVAL.into());
        }
        self.open_path(file_id, path.as_bytes(), flags, mode, ctx)
    }

    fn open_bytes(
        &mut self,
        path: &[u8],
        flags: OpenFlags,
        mode: u32,
        ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let Some((file_id, expected)) = self.pending.take() else {
            return Err(Errno::EINVAL.into());
        };
        // The server loop records the inline path (empty for a captured OPEN_AT). A non-empty
        // expectation must still match the exact bytes.
        if !expected.is_empty() && expected.as_slice() != path {
            return Err(Errno::EINVAL.into());
        }
        self.open_path(file_id, path, flags, mode, ctx)
    }

    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        if offset != 0 {
            return Err(Errno::EINVAL.into());
        }
        let (ino, cursor, dir_cookie, flags) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (
                open.file.ino,
                open.cursor(),
                open.file.dir_cookie,
                open.flags,
            )
        };
        if !flags.readable() {
            return Err(Errno::EBADF.into());
        }
        let stat = self.fs.stat(ino)?;
        if stat.mode & S_IFMT == S_IFDIR {
            let (read, next) = self.fs.readdir(ino, dir_cookie, buffer)?;
            let open = self.opens.get_mut(file).ok_or(Errno::EBADF)?;
            open.file.dir_cookie = next;
            Ok(read)
        } else {
            let read = self.read_with_resident(ino, cursor, buffer)?;
            let open = self.opens.get_mut(file).ok_or(Errno::EBADF)?;
            let cursor = open.cursor().checked_add(read as u64).ok_or(Errno::EFBIG)?;
            open.set_cursor(cursor);
            Ok(read)
        }
    }

    fn write(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
        if offset != 0 {
            return Err(Errno::EINVAL.into());
        }
        let (ino, cursor, flags) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file.ino, open.cursor(), open.flags)
        };
        if !flags.writable() {
            return Err(Errno::EBADF.into());
        }
        if self.fs.is_read_only() {
            return Err(Errno::EROFS.into());
        }
        // FreeBSD `vn_write` reads the vnode size under the vnode lock for `IO_APPEND`
        // (`vfs_vnops.c`); the per-open cursor is never the append position. The handler
        // dispatches one request at a time, so this stat and the following write are one
        // provider-serialized append.
        let start = if flags.append() {
            self.fs.stat(ino)?.size
        } else {
            cursor
        };
        let written = self.write_with_backing(ino, start, buffer)?;
        let open = self.opens.get_mut(file).ok_or(Errno::EBADF)?;
        let cursor = start.checked_add(written as u64).ok_or(Errno::EFBIG)?;
        open.set_cursor(cursor);
        Ok(written)
    }

    fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        let (ino, flags) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file.ino, open.flags)
        };
        // A public PREAD needs READ on its native handle. The kernel exec
        // reader alone can submit PREAD on an execute-only description.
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
        if self.fs.is_read_only() {
            return Err(Errno::EROFS.into());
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
        let target = i128::from(base)
            .checked_add(i128::from(offset))
            .ok_or(Errno::EINVAL)?;
        if target < 0 || target > u64::MAX as i128 {
            return Err(Errno::EINVAL.into());
        }
        let target = target as u64;
        self.opens
            .get_mut(file)
            .ok_or(Errno::EBADF)?
            .set_cursor(target);
        Ok(target)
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

    /// Context-free CALL is not a valid path entry point: the broker submits `call_with`, which
    /// carries the authenticated caller stamp. Keeping this ENOSYS prevents an opener identity
    /// from becoming the mutation authority.
    fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
        if let Some(op) = raw_append_op(request) {
            return self.append_call(file, op, request, response);
        }
        let _ = (file, request, response);
        Err(Errno::ENOSYS.into())
    }

    fn call_with(
        &mut self,
        file: u64,
        request: &[u8],
        response: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<CallReply> {
        if let Some(op) = raw_append_op(request) {
            return self
                .append_call(file, op, request, response)
                .map(CallReply::new);
        }
        // The provider owns the page lane at scheme file id zero; a client OFD starts at one.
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
        let written = self.call_with_credentials(file, request, response, &ctx.credentials)?;
        Ok(CallReply::new(written))
    }
}

impl<F: FileSystem> FsHandler<F> {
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
        let live = self.live_reference(ino)?;
        let incarnation = live >> 32;
        if incarnation == 0 {
            return Err(Errno::EIO.into());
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
            u64::from(ino),
            incarnation,
            stat.size,
            map.offset,
            map.len,
            max_prot,
        )?;
        if !self.backings.contains_key(&lease.backing) {
            if let Err(error) = self.reference(ino, false) {
                let _ = provider::close_grant(grant);
                return Err(error.into());
            }
            self.backings.insert(lease.backing, (ino, lease.lease));
        }
        self.lease.insert(ino, (lease.backing, lease.seq));
        if stat.nlink == 0
            && let Err(error) = provider::forget(self.ctl, lease.backing)
        {
            let _ = provider::close_grant(grant);
            return Err(error.into());
        }
        let mut rights = Rights::READ.union(Rights::MAP).union(Rights::TRANSFER);
        if text {
            rights = rights.union(Rights::EXEC);
        }
        if shared && flags.writable() {
            rights = rights.union(Rights::WRITE);
        }
        let mut reply = CallReply::new(0);
        if let Err(error) = reply.attach(grant, rights.bits()) {
            let _ = provider::close_grant(grant);
            return Err(error);
        }
        Ok(reply)
    }

    /// Service one provider-owned page operation.
    fn managed(&mut self, packet: ManagedPacket, ctx: &Ctx) -> HandlerResult<CallReply> {
        let Some(key) = packet.key() else {
            return Err(Errno::EINVAL.into());
        };
        let ino = u32::try_from(key.ino).map_err(|_| Errno::EINVAL)?;
        if self.backings.get(&packet.backing) != Some(&(ino, packet.token))
            || self.live.get(&ino).map(|live| live >> 32) != Some(key.incarnation)
            || (packet.op != FILE_RELEASE
                && self.lease.get(&ino) != Some(&(packet.backing, packet.seq)))
        {
            return Err(Errno::ESTALE.into());
        }
        match packet.op {
            FILE_PAGE_IN | FILE_PAGE_IN_RUN => {
                let offset = packet.page.saturating_mul(PAGE);
                let mut offer = usize::from(packet.run_pages.max(1)) * PAGE as usize;
                let buffer = &mut self.pager_buffer;
                if buffer
                    .try_reserve_exact(offer.saturating_sub(buffer.len()))
                    .is_err()
                {
                    if offer == PAGE as usize {
                        return Err(Errno::ENOMEM.into());
                    }
                    offer = PAGE as usize;
                    buffer
                        .try_reserve_exact(offer.saturating_sub(buffer.len()))
                        .map_err(|_| Errno::ENOMEM)?;
                }
                buffer.resize(offer, 0);
                let read = if packet.op == FILE_PAGE_IN_RUN {
                    self.fs
                        .read_pager_prefix(ino, offset, buffer, PAGE as usize)?
                } else {
                    self.fs.read_pager(ino, offset, buffer)?
                };
                if read == 0 {
                    return Err(Errno::ENXIO.into());
                }
                provider::page_bytes_in(
                    ctx.request,
                    packet.token,
                    buffer.get(..read).ok_or(Errno::EIO)?,
                )?;
                Ok(CallReply::new(0))
            }
            FILE_PAGE_OUT => {
                let offset = packet.page.saturating_mul(PAGE);
                let stat = self.fs.stat(ino)?;
                if offset >= stat.size {
                    return Err(Errno::ENXIO.into());
                }
                let valid =
                    usize::try_from((stat.size - offset).min(PAGE)).map_err(|_| Errno::EIO)?;
                let mut buffer = alloc::vec![0u8; valid];
                provider::page_bytes_out(ctx.request, packet.token, &mut buffer)?;
                let written = self.fs.write(ino, offset, &buffer)?;
                if written != valid {
                    return Err(Errno::EIO.into());
                }
                Ok(CallReply::new(0))
            }
            FILE_FLUSH => {
                self.fs.sync()?;
                Ok(CallReply::new(0))
            }
            FILE_RELEASE => {
                if self.backings.remove(&packet.backing).is_some() {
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

#[cfg(test)]
#[path = "handler_ut.rs"]
mod tests;

#[cfg(test)]
#[path = "permission_ut.rs"]
mod permission_tests;
