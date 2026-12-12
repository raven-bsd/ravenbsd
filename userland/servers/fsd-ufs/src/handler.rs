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
use raven_proto_fs::{
    ACCESS_EXEC, ACCESS_READ, ACCESS_WRITE, CALL_HEADER_LEN, Call, CallRequest, CallResponse,
    Credentials, MAX_PATH, OpenFlags, S_IFDIR, S_IFMT, SetTime, Stat, StatFs, StatVfs,
    WIRE_OPEN_APPEND,
};
use raven_scheme::{Ctx, Handler, HandlerResult, OpenTable, Opened};

/// Aggregate open-file-description budget.
pub const MAX_OPEN_FILES: usize = 256;

/// V1 FS control op: set the open description's append flag from flags bit 0.
const OP_SET_APPEND: u16 = 26;
/// V1 FS control op: report the append flag as a status plus little-endian `u32` bool.
const OP_GET_APPEND: u16 = 27;

/// The fd-status opcode of an exact V1 FS header, if it is one this server owns.
fn raw_append_op(request: &[u8]) -> Option<u16> {
    if request.len() != CALL_HEADER_LEN {
        return None;
    }
    let version = u16::from_le_bytes([request[0], request[1]]);
    if version != raven_proto_fs::VERSION {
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

    /// Read inode attributes.
    fn stat(&mut self, ino: u32) -> Result<Stat, Errno>;

    /// Read file data at `offset`; a short read is end-of-file.
    fn read(&mut self, ino: u32, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno>;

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
    dir_cookie: u64,
    credentials: Credentials,
}

/// A stateful read-only filesystem handler.
pub struct FsHandler<F: FileSystem> {
    fs: F,
    opens: OpenTable<OpenState>,
    refs: BTreeMap<u32, u32>,
    pending: Option<(u64, Vec<u8>)>,
    now: fn() -> i64,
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
            refs: BTreeMap::new(),
            pending: None,
            now,
        }
    }

    fn clock(&self) -> i64 {
        (self.now)()
    }

    fn reference(&mut self, ino: u32) -> Result<(), Errno> {
        let count = self.refs.entry(ino).or_insert(0);
        *count = count.checked_add(1).ok_or(Errno::EMFILE)?;
        Ok(())
    }

    /// Drop one open-description reference; the last one retires a zero-link inode.
    fn dereference(&mut self, ino: u32) {
        let Some(count) = self.refs.get_mut(&ino) else {
            return;
        };
        if *count > 1 {
            *count -= 1;
            return;
        }
        self.refs.remove(&ino);
        if self.fs.is_unlinked(ino).unwrap_or(false) {
            let _ = self.fs.inactive(ino);
        }
    }

    /// Free a namespace-removed inode when no open description still references it.
    fn release_if_unreferenced(&mut self, ino: u32) {
        if self.refs.get(&ino).copied().unwrap_or(0) == 0
            && self.fs.is_unlinked(ino).unwrap_or(false)
        {
            let _ = self.fs.inactive(ino);
        }
    }

    /// Record the kernel file id and path of the next `OPEN`.
    ///
    /// `raven-scheme` does not pass the kernel file id to the handler, so the
    /// server loop and host tests set this before dispatch.
    pub fn expect_open(&mut self, file_id: u64, path: &[u8]) {
        self.pending = Some((file_id, path.to_vec()));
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

impl<F: FileSystem> Handler for FsHandler<F> {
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
        let path = path.as_bytes();
        if expected.as_slice() != path {
            return Err(Errno::EINVAL.into());
        }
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
        if flags.truncate() {
            self.fs.truncate(ino, 0)?;
        }
        let stat = self.fs.stat(ino)?;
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
        let cursor = if flags.append() { stat.size } else { 0 };
        self.reference(ino)?;
        if let Err(error) = self.opens.insert_with_id(
            file_id,
            OpenState {
                ino,
                dir_cookie: 0,
                credentials: ctx.credentials,
            },
            flags,
        ) {
            self.dereference(ino);
            return Err(error.into());
        }
        if let Some(open) = self.opens.get_mut(file_id) {
            open.set_cursor(cursor);
        }
        Ok(Opened::File(file_id))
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
            let read = self.fs.read(ino, cursor, buffer)?;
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
        let written = self.fs.write(ino, start, buffer)?;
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
        if !flags.readable() {
            return Err(Errno::EBADF.into());
        }
        let stat = self.fs.stat(ino)?;
        if stat.mode & S_IFMT == S_IFDIR {
            return Err(Errno::EISDIR.into());
        }
        Ok(self.fs.read(ino, offset, buffer)?)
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
        Ok(self.fs.write(ino, offset, buffer)?)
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
            self.dereference(state.ino);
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
        if let Some(op) = raw_append_op(request) {
            return self.append_call(file, op, request, response);
        }
        let credentials = self.opens.get(file).ok_or(Errno::EBADF)?.file.credentials;
        let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
        match decoded.call {
            Call::Readlink { path } => {
                if let Err(error) = self.check_traverse(parent_path(path), &credentials) {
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
                if let Err(error) = self.check_traverse(parent_path(path), &credentials) {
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
            Call::Unlink { path } => match self.fs.unlink(path) {
                Ok(ino) => {
                    self.release_if_unreferenced(ino);
                    self.status(response, 0)
                }
                Err(error) => self.status(response, -i32::from(error.0)),
            },
            Call::Rmdir { path } => match self.fs.rmdir(path) {
                Ok(ino) => {
                    self.release_if_unreferenced(ino);
                    self.status(response, 0)
                }
                Err(error) => self.status(response, -i32::from(error.0)),
            },
            Call::Rename { from, to } => match self.fs.rename(from, to) {
                Ok(retired) => {
                    if let Some(ino) = retired {
                        self.release_if_unreferenced(ino);
                    }
                    self.status(response, 0)
                }
                Err(error) => self.status(response, -i32::from(error.0)),
            },
            Call::Truncate { size } => {
                let (ino, flags) = {
                    let open = self.opens.get(file).ok_or(Errno::EBADF)?;
                    (open.file.ino, open.flags)
                };
                if !flags.writable() {
                    return self.status(response, -i32::from(Errno::EBADF.0));
                }
                let result = self.fs.truncate(ino, size);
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
                let result = self.fs.fallocate(ino, offset, len);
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
                let result = self.fs.chmod(path, mode);
                self.result(response, result)
            }
            Call::Link { path, target } => {
                if let Err(error) = self.check_traverse(parent_path(path), &credentials) {
                    return self.status(response, -i32::from(error.0));
                }
                let result = self.fs.link(path, target);
                self.result(response, result)
            }
            Call::Chown { uid, gid, path } | Call::Lchown { uid, gid, path } => {
                let follow = matches!(decoded.call, Call::Chown { .. });
                if let Err(error) = self.check_traverse(path, &credentials) {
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
                if let Err(error) = check_chown(&credentials, &stat, uid, gid) {
                    return self.status(response, -i32::from(error.0));
                }
                let result = self.fs.chown(path, uid, gid, follow);
                self.result(response, result)
            }
            Call::Fchown { uid, gid } => {
                let ino = self.opens.get(file).ok_or(Errno::EBADF)?.file.ino;
                let stat = match self.fs.stat(ino) {
                    Ok(stat) => stat,
                    Err(error) => return self.status(response, -i32::from(error.0)),
                };
                if let Err(error) = check_chown(&credentials, &stat, uid, gid) {
                    return self.status(response, -i32::from(error.0));
                }
                let result = self.fs.fchown(ino, uid, gid);
                self.result(response, result)
            }
            Call::Mkfifo { mode, path } => {
                let mode = u16::try_from((mode & 0o7777) & !credentials.umask)
                    .map_err(|_| Errno::EINVAL)?;
                if let Err(error) = self.check_traverse(parent_path(path), &credentials) {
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
                if let Err(error) = self.check_traverse(parent_path(path), &credentials) {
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
                if let Err(error) = self.check_traverse(path, &credentials) {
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
                if let Err(error) = check_utimens(&credentials, &stat, explicit) {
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
            Call::Mount { .. } | Call::Umount { .. } | Call::Mmap { .. } => {
                self.status(response, -i32::from(Errno::EINVAL.0))
            }
            Call::Access { mode, path } => {
                if let Err(error) = self.check_traverse(path, &credentials) {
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
                let allowed = credentials.permitted(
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

#[cfg(test)]
#[path = "handler_ut.rs"]
mod tests;
