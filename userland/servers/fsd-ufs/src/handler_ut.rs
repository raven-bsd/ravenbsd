// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Handler tests over a small scripted filesystem.

use alloc::vec;
use alloc::vec::Vec;

use raven_abi::types::Handle;
use raven_proto_fs::{
    Call, CallRequest, CallResponse, Credentials, DT_DIR, DT_REG, DirEntry, DirEntryHeader,
    EXPECT_MISSING, FsNode, FsNodeReply, MAX_PATH, O_CREAT, O_RDWR, S_IFDIR, S_IFLNK, S_IFMT,
    S_IFREG, Stat, StatFs,
};
use raven_scheme::HandlerError;

use super::*;

const ROOT: u32 = 2;
const FILE: u32 = 3;
const DIR: u32 = 4;
const LINK: u32 = 5;

struct FakeFs {
    data: Vec<u8>,
    writable: bool,
    created: Vec<Vec<u8>>,
    created_files: Vec<Vec<u8>>,
    unlinked: Vec<Vec<u8>>,
    rmdirs: Vec<Vec<u8>>,
    renames: Vec<(u32, Vec<u8>, u32, Vec<u8>)>,
    links: Vec<(u32, Vec<u8>, u32)>,
    chmods: Vec<(u32, u16)>,
    chowns: Vec<(u32, u32, u32)>,
    utimens: Vec<(u32, Option<i64>, Option<i64>)>,
    created_file: Option<(u16, u32, u32)>,
    reserved: Vec<(u32, u64, u64)>,
    unlinked_inodes: Vec<u32>,
    inactive: Vec<u32>,
    sync_calls: usize,
    fsyncs: Vec<u32>,
    sync_error: Option<Errno>,
}

impl FakeFs {
    fn new() -> Self {
        Self {
            data: b"hello\n".to_vec(),
            writable: false,
            created: Vec::new(),
            created_files: Vec::new(),
            unlinked: Vec::new(),
            rmdirs: Vec::new(),
            renames: Vec::new(),
            links: Vec::new(),
            chmods: Vec::new(),
            chowns: Vec::new(),
            utimens: Vec::new(),
            created_file: None,
            reserved: Vec::new(),
            unlinked_inodes: Vec::new(),
            inactive: Vec::new(),
            sync_calls: 0,
            fsyncs: Vec::new(),
            sync_error: None,
        }
    }

    fn writable() -> Self {
        Self {
            writable: true,
            ..Self::new()
        }
    }

    fn root(&self) -> u32 {
        ROOT
    }

    fn lookup_child(&mut self, dir: u32, name: &[u8]) -> Result<u32, Errno> {
        if dir != ROOT {
            return Err(Errno::ENOTDIR);
        }
        match name {
            b"file" => Ok(FILE),
            b"dir" => Ok(DIR),
            b"link" => Ok(LINK),
            _ => Err(Errno::ENOENT),
        }
    }

    fn parent_of(&mut self, ino: u32) -> Result<u32, Errno> {
        if ino == ROOT { Ok(ROOT) } else { Ok(ROOT) }
    }

    fn create_file_at(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
        _exclusive: bool,
    ) -> Result<u32, Errno> {
        let _ = (parent, mode, uid, gid);
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.created_files.push(name.to_vec());
        Ok(FILE)
    }

    fn stat_for(ino: u32) -> Stat {
        match ino {
            FILE => Stat {
                ino: u64::from(FILE),
                size: 6,
                mode: S_IFREG | 0o644,
                nlink: 1,
                uid: 1000,
                gid: 100,
                ..Stat::default()
            },
            DIR => Stat {
                ino: u64::from(DIR),
                size: 64,
                mode: S_IFDIR | 0o755,
                nlink: 2,
                ..Stat::default()
            },
            LINK => Stat {
                ino: u64::from(LINK),
                size: 6,
                mode: S_IFLNK | 0o777,
                nlink: 1,
                ..Stat::default()
            },
            _ => Stat {
                ino: u64::from(ROOT),
                size: 128,
                mode: S_IFDIR | 0o755,
                nlink: 3,
                ..Stat::default()
            },
        }
    }
}

impl FileSystem for FakeFs {
    fn parent_of(&mut self, ino: u32) -> Result<u32, Errno> {
        let _ = ino;
        Ok(ROOT)
    }

    fn chmod_ino(&mut self, ino: u32, mode: u16) -> Result<(), Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.chmods.push((ino, mode));
        Ok(())
    }

    fn chown_ino(&mut self, ino: u32, uid: u32, gid: u32) -> Result<(), Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.chowns.push((ino, uid, gid));
        Ok(())
    }

    fn utimens_ino(
        &mut self,
        ino: u32,
        atime: Option<i64>,
        mtime: Option<i64>,
    ) -> Result<(), Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.utimens.push((ino, atime, mtime));
        Ok(())
    }

    fn unlink_at(&mut self, _parent: u32, name: &[u8]) -> Result<(), Errno> {
        self.unlinked.push(name.to_vec());
        Ok(())
    }

    fn rename_at(
        &mut self,
        from_parent: u32,
        from_name: &[u8],
        to_parent: u32,
        to_name: &[u8],
    ) -> Result<(), Errno> {
        self.renames
            .push((from_parent, from_name.to_vec(), to_parent, to_name.to_vec()));
        Ok(())
    }

    fn link_at(&mut self, parent: u32, name: &[u8], target: u32) -> Result<(), Errno> {
        self.links.push((parent, name.to_vec(), target));
        Ok(())
    }

    fn rmdir_at(&mut self, _parent: u32, name: &[u8]) -> Result<(), Errno> {
        self.rmdirs.push(name.to_vec());
        Ok(())
    }

    fn root(&self) -> u32 {
        ROOT
    }

    fn lookup_child(&mut self, dir: u32, name: &[u8]) -> Result<u32, Errno> {
        if dir != ROOT {
            return Err(Errno::ENOTDIR);
        }
        match name {
            b"file" => Ok(FILE),
            b"dir" => Ok(DIR),
            b"link" => Ok(LINK),
            _ => Err(Errno::ENOENT),
        }
    }

    fn create_file_at(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
        _exclusive: bool,
    ) -> Result<u32, Errno> {
        let _ = (parent, mode, uid, gid);
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.created_files.push(name.to_vec());
        Ok(FILE)
    }

    fn resolve(&mut self, path: &[u8]) -> Result<u32, Errno> {
        match path {
            b"" | b"/" => Ok(ROOT),
            b"/file" => Ok(FILE),
            b"/dir" => Ok(DIR),
            b"/link" => Ok(FILE),
            _ => Err(Errno::ENOENT),
        }
    }

    fn resolve_nofollow(&mut self, path: &[u8]) -> Result<u32, Errno> {
        match path {
            b"/link" | b"/dangling" | b"dangling" => Ok(LINK),
            _ => self.resolve(path),
        }
    }

    fn stat(&mut self, ino: u32) -> Result<Stat, Errno> {
        let mut stat = Self::stat_for(ino);
        if ino == FILE {
            stat.size = self.data.len() as u64;
        }
        Ok(stat)
    }

    fn write(&mut self, ino: u32, offset: u64, data: &[u8]) -> Result<usize, Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        if ino != FILE {
            return Err(Errno::EISDIR);
        }
        let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let end = start.checked_add(data.len()).ok_or(Errno::EFBIG)?;
        if end > self.data.len() {
            self.data.resize(end, 0);
        }
        self.data[start..end].copy_from_slice(data);
        Ok(data.len())
    }

    fn read(&mut self, ino: u32, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        if ino != FILE {
            return Err(Errno::EISDIR);
        }
        let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let available = self.data.get(start..).unwrap_or(&[]);
        let length = available.len().min(buffer.len());
        buffer[..length].copy_from_slice(&available[..length]);
        Ok(length)
    }

    fn readdir(&mut self, ino: u32, cookie: u64, buffer: &mut [u8]) -> Result<(usize, u64), Errno> {
        if ino != DIR && ino != ROOT {
            return Err(Errno::ENOTDIR);
        }
        if cookie != 0 {
            return Ok((0, 0));
        }
        if buffer.len() < 24 {
            return Err(Errno::EINVAL);
        }
        let entry = DirEntry {
            header: DirEntryHeader {
                ino: u64::from(FILE),
                kind: DT_REG,
                name_len: 4,
                pad: [0; 6],
            },
            name: b"file",
        };
        let length = entry.encoded_len();
        entry
            .encode(&mut buffer[..length])
            .map_err(|_| Errno::EIO)?;
        Ok((length, 1))
    }

    fn readlink(&mut self, ino: u32, buffer: &mut [u8]) -> Result<usize, Errno> {
        if ino != LINK {
            return Err(Errno::EINVAL);
        }
        let target = b"target";
        buffer[..target.len()].copy_from_slice(target);
        Ok(target.len())
    }

    fn statfs(&self) -> StatFs {
        StatFs {
            block_size: 4096,
            blocks: 100,
            free_blocks: 40,
            files: 20,
            free_files: 10,
        }
    }

    fn is_read_only(&self) -> bool {
        !self.writable
    }

    fn sync(&mut self) -> Result<(), Errno> {
        self.sync_calls += 1;
        match self.sync_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn fsync(&mut self, ino: u32) -> Result<(), Errno> {
        self.fsyncs.push(ino);
        self.sync()
    }

    fn fallocate(&mut self, ino: u32, offset: u64, len: u64) -> Result<(), Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.reserved.push((ino, offset, len));
        Ok(())
    }

    fn create_file(
        &mut self,
        path: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
        _exclusive: bool,
    ) -> Result<u32, Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.created_files.push(path.to_vec());
        self.created_file = Some((mode, uid, gid));
        Ok(FILE)
    }

    fn mkdir(&mut self, path: &[u8], _mode: u16, _uid: u32, _gid: u32) -> Result<(), Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.created.push(path.to_vec());
        Ok(())
    }

    fn unlink(&mut self, _path: &[u8]) -> Result<u32, Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.unlinked_inodes.push(FILE);
        Ok(FILE)
    }

    fn rmdir(&mut self, _path: &[u8]) -> Result<u32, Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.unlinked_inodes.push(DIR);
        Ok(DIR)
    }

    fn rename(&mut self, _from: &[u8], _to: &[u8]) -> Result<Option<u32>, Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.unlinked_inodes.push(FILE);
        Ok(Some(FILE))
    }

    fn inactive(&mut self, ino: u32) -> Result<(), Errno> {
        self.unlinked_inodes.retain(|item| *item != ino);
        self.inactive.push(ino);
        Ok(())
    }

    fn is_unlinked(&mut self, ino: u32) -> Result<bool, Errno> {
        Ok(self.unlinked_inodes.contains(&ino))
    }
}

fn ctx() -> Ctx {
    Ctx {
        request: Handle(1),
        token: 1,
        buffer_len: 0,
        response_len: 0,
        credentials: Credentials::ROOT,
        // The fake filesystem has no per-process root prefix (K224): zero is unrooted.
        root_len: 0,
        base_proxy: 0,
        root_proxy: 0,
        trace_id: 0,
    }
}

fn open(handler: &mut FsHandler<FakeFs>, id: u64, path: &str, flags: OpenFlags) -> Opened {
    handler.expect_open(id, path.as_bytes());
    handler.open_with(path, flags, 0, &ctx()).expect("open")
}

fn opened() -> FsHandler<FakeFs> {
    let mut handler = FsHandler::new(FakeFs::new());
    match open(&mut handler, 7, "/file", OpenFlags::READ) {
        Opened::File(7) => {}
        other => panic!("unexpected open result: {other:?}"),
    }
    handler
}

#[test]
fn opens_the_root_and_files() {
    let mut handler = FsHandler::new(FakeFs::new());
    for (id, path) in [(7, ""), (8, "/"), (9, "/file"), (10, "/dir")] {
        match open(&mut handler, id, path, OpenFlags::READ) {
            Opened::File(file) => assert_eq!(file, id),
            other => panic!("unexpected open result: {other:?}"),
        }
    }
    assert_eq!(handler.opens.len(), 4);
}

#[test]
fn create_passes_the_authenticated_mode_and_owner() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.expect_open(20, b"/new");
    let mut ctx = ctx();
    ctx.credentials.euid = 1000;
    ctx.credentials.egid = 100;
    ctx.credentials.umask = 0o027;
    let flags = OpenFlags::from_linux(0o100 | 2).expect("create flags");
    match handler.open_with("/new", flags, 0o666, &ctx) {
        Ok(Opened::File(20)) => {}
        other => panic!("unexpected create result: {other:?}"),
    }
    assert_eq!(handler.fs.created_file, Some((0o640, 1000, 100)));
}

#[test]
fn write_and_create_are_rejected() {
    let mut handler = FsHandler::new(FakeFs::new());
    for (index, flags) in [
        OpenFlags::WRITE,
        OpenFlags::READ_WRITE,
        OpenFlags::from_linux(0o100 | 1).expect("flags"),
    ]
    .into_iter()
    .enumerate()
    {
        handler.expect_open(20 + index as u64, b"/file");
        assert_eq!(
            handler
                .open_with("/file", flags, 0, &ctx())
                .expect_err("read-only"),
            HandlerError::Errno(Errno::EROFS)
        );
    }
}

#[test]
fn directory_flag_requires_a_directory() {
    let mut handler = FsHandler::new(FakeFs::new());
    handler.expect_open(7, b"/file");
    assert_eq!(
        handler
            .open_with(
                "/file",
                OpenFlags::from_linux(0o200000).expect("flags"),
                0,
                &ctx()
            )
            .expect_err("not a directory"),
        HandlerError::Errno(Errno::ENOTDIR)
    );
}

#[test]
fn read_advances_the_file_cursor() {
    let mut handler = opened();
    let mut response = [0u8; 16];
    assert_eq!(handler.read(7, 0, &mut response[..8]).expect("read"), 6);
    assert_eq!(&response[..6], b"hello\n");
    assert_eq!(handler.read(7, 0, &mut response[..8]).expect("eof"), 0);
    assert_eq!(
        handler.read(7, 1, &mut response[..8]).expect_err("offset"),
        HandlerError::Errno(Errno::EINVAL)
    );
    assert_eq!(
        handler
            .read(8, 0, &mut response[..8])
            .expect_err("bad file"),
        HandlerError::Errno(Errno::EBADF)
    );
}

#[test]
fn append_writes_use_the_vnode_eof() {
    let mut handler = FsHandler::new(FakeFs::writable());
    let append =
        OpenFlags::from_linux(raven_proto_fs::O_WRONLY | raven_proto_fs::O_APPEND).expect("append");
    open(&mut handler, 7, "/file", append);
    open(&mut handler, 8, "/file", append);

    // Two independent append opens retain both writes instead of overwriting at their
    // stale open-time cursor.
    assert_eq!(handler.write(7, 0, b"a").expect("first append"), 1);
    assert_eq!(handler.write(8, 0, b"b").expect("second append"), 1);
    assert_eq!(handler.fs.data, b"hello\nab");

    // An intervening seek does not redirect the next append write.
    handler.seek(7, 0, 0).expect("seek to start");
    assert_eq!(handler.write(7, 0, b"c").expect("append after seek"), 1);
    assert_eq!(handler.fs.data, b"hello\nabc");

    // A status update delivered to the provider is honoured on the next write.
    open(&mut handler, 9, "/file", OpenFlags::WRITE);
    handler.opens.get_mut(9).expect("open 9").flags = append;
    assert_eq!(
        handler
            .write(9, 0, b"d")
            .expect("append after status update"),
        1
    );
    assert_eq!(handler.fs.data, b"hello\nabcd");

    // A positioned write keeps its explicit offset and never appends.
    assert_eq!(handler.pwrite(7, 1, b"Z").expect("positioned write"), 1);
    assert_eq!(handler.fs.data, b"hZllo\nabcd");
}

#[test]
fn directory_read_advances_the_cookie() {
    let mut handler = FsHandler::new(FakeFs::new());
    match open(&mut handler, 7, "/dir", OpenFlags::READ) {
        Opened::File(7) => {}
        other => panic!("unexpected open result: {other:?}"),
    }
    let mut buffer = [0u8; 64];
    let read = handler.read(7, 0, &mut buffer).expect("readdir");
    assert_eq!(read, 24);
    assert_eq!(handler.read(7, 0, &mut buffer).expect("eof"), 0);
}

#[test]
fn fstat_and_dup_keep_the_inode() {
    let mut handler = opened();
    let stat = handler.fstat(7).expect("fstat");
    assert_eq!(stat.ino, u64::from(FILE));
    assert_eq!(stat.mode & S_IFMT, S_IFREG);
    let dup = handler.dup(7).expect("dup");
    assert_eq!(dup, 7);
    let stat = handler.fstat(dup).expect("fstat dup");
    assert_eq!(stat.ino, u64::from(FILE));
    handler.close(dup).expect("close dup");
    assert!(handler.fstat(7).is_ok());
    handler.close(7).expect("close last");
    assert!(handler.fstat(7).is_err());
}

#[test]
fn readlink_call_returns_the_target() {
    let mut handler = opened();
    let request = CallRequest::new(Call::Readlink { path: b"/link" });
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; MAX_PATH + 8];
    let length = handler
        .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
        .expect("call");
    match CallResponse::decode(request.op(), &response[..length]).expect("response") {
        CallResponse::Readlink { status: 0, target } => assert_eq!(target, b"target"),
        other => panic!("unexpected response: {other:?}"),
    }
}

#[test]
fn readlink_does_not_follow_the_final_symlink() {
    let mut handler = opened();
    for path in [b"dangling".as_slice(), b"/dangling"] {
        let request = CallRequest::new(Call::Readlink { path });
        let mut encoded = [0u8; 640];
        let length = request.encode(&mut encoded).expect("encode");
        let mut response = [0u8; MAX_PATH + 8];
        let length = handler
            .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
            .expect("call");
        match CallResponse::decode(request.op(), &response[..length]).expect("response") {
            CallResponse::Readlink { status: 0, target } => assert_eq!(target, b"target"),
            other => panic!("readlink {path:?} returned {other:?}"),
        }
    }
}

#[test]
fn write_calls_return_erofs_and_sync_is_a_noop() {
    let mut handler = opened();
    let mut encoded = [0u8; 640];
    let mut response = [0u8; 64];

    for call in [
        Call::Mkdir {
            mode: 0o755,
            path: b"/new",
        },
        Call::Unlink { path: b"/file" },
        Call::Rmdir { path: b"/dir" },
        Call::Rename {
            from: b"/file",
            to: b"/other",
        },
        Call::Symlink {
            path: b"/new",
            target: b"file",
        },
        Call::Chmod {
            mode: 0o600,
            path: b"/file",
        },
    ] {
        let request = CallRequest::new(call);
        let length = request.encode(&mut encoded).expect("encode");
        let length = handler
            .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
            .expect("call");
        match CallResponse::decode(request.op(), &response[..length]).expect("response") {
            CallResponse::Status(status) => {
                assert_eq!(status, -i32::from(Errno::EROFS.0))
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }

    let request = CallRequest::new(Call::Truncate { size: 0 });
    let length = request.encode(&mut encoded).expect("encode");
    let length = handler
        .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
        .expect("call");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("response"),
        CallResponse::Status(-i32::from(Errno::EBADF.0))
    );

    let request = CallRequest::new(Call::Sync);
    let length = request.encode(&mut encoded).expect("encode");
    let length = handler
        .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
        .expect("call");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("response"),
        CallResponse::Status(0)
    );
}

#[test]
fn statfs_call_returns_the_record() {
    let mut handler = opened();
    let request = CallRequest::new(Call::Statfs);
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
        .expect("call");
    match CallResponse::decode(request.op(), &response[..length]).expect("response") {
        CallResponse::StatFs { status: 0, statfs } => {
            assert_eq!(statfs.block_size, 4096);
            assert_eq!(statfs.blocks, 100);
            assert_eq!(statfs.free_files, 10);
        }
        other => panic!("unexpected response: {other:?}"),
    }
}

#[test]
fn a_non_utf8_name_reaches_the_filesystem_unchanged() {
    let mut handler = FsHandler::new(FakeFs::writable());
    match open(&mut handler, 7, "/", OpenFlags::READ) {
        Opened::File(7) => {}
        other => panic!("unexpected open result: {other:?}"),
    }
    let path = b"\xff\xfe";
    let request = CallRequest::new(Call::Mkdir { mode: 0o755, path });
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
        .expect("call");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("response"),
        CallResponse::Status(0)
    );
    assert_eq!(handler.fs.created, vec![path.to_vec()]);
}

#[test]
fn calls_need_an_open_file() {
    let mut handler = FsHandler::new(FakeFs::new());
    let request = CallRequest::new(Call::Sync);
    let mut encoded = [0u8; 32];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 32];
    assert_eq!(
        handler
            .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
            .expect_err("not open"),
        HandlerError::Errno(Errno::EBADF)
    );
}

#[test]
fn fallocate_reserves_the_whole_range_on_a_writable_file() {
    let mut handler = FsHandler::new(FakeFs::writable());
    match open(&mut handler, 7, "/file", OpenFlags::WRITE) {
        Opened::File(7) => {}
        other => panic!("unexpected open result: {other:?}"),
    }
    let request = CallRequest::new(Call::Fallocate {
        offset: 4096,
        len: 8192,
    });
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
        .expect("call");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("response"),
        CallResponse::Status(0)
    );
    assert_eq!(handler.fs.reserved, vec![(FILE, 4096, 8192)]);
}

fn call_status(handler: &mut FsHandler<FakeFs>, file: u64, call: Call) -> i32 {
    let request = CallRequest::new(call);
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call_with_credentials(file, &encoded[..length], &mut response, &ctx().credentials)
        .expect("call");
    match CallResponse::decode(request.op(), &response[..length]).expect("response") {
        CallResponse::Status(status) => status,
        other => panic!("unexpected response: {other:?}"),
    }
}

#[test]
fn unlink_of_an_open_file_waits_for_the_last_close() {
    let mut handler = FsHandler::new(FakeFs::writable());
    open(&mut handler, 7, "/file", OpenFlags::READ);
    assert_eq!(
        call_status(&mut handler, 7, Call::Unlink { path: b"/file" }),
        0
    );
    assert!(
        handler.fs.inactive.is_empty(),
        "a pinned unlink retired the inode early"
    );
    handler.close(7).expect("close");
    assert_eq!(handler.fs.inactive, vec![FILE]);
}

#[test]
fn unlink_without_an_open_reference_retires_immediately() {
    let mut handler = FsHandler::new(FakeFs::writable());
    open(&mut handler, 7, "/dir", OpenFlags::READ);
    assert_eq!(
        call_status(&mut handler, 7, Call::Unlink { path: b"/file" }),
        0
    );
    assert_eq!(handler.fs.inactive, vec![FILE]);
}

#[test]
fn dup_keeps_the_retired_inode_until_every_reference_closes() {
    let mut handler = FsHandler::new(FakeFs::writable());
    open(&mut handler, 7, "/file", OpenFlags::READ);
    assert_eq!(handler.dup(7).expect("dup"), 7);
    assert_eq!(
        call_status(&mut handler, 7, Call::Unlink { path: b"/file" }),
        0
    );
    handler.close(7).expect("close duplicate");
    assert!(
        handler.fs.inactive.is_empty(),
        "the shared description is still open"
    );
    handler.close(7).expect("close last");
    assert_eq!(handler.fs.inactive, vec![FILE]);
}

#[test]
fn pinned_rmdir_waits_for_the_held_directory_to_close() {
    let mut handler = FsHandler::new(FakeFs::writable());
    open(&mut handler, 7, "/dir", OpenFlags::READ);
    assert_eq!(
        call_status(&mut handler, 7, Call::Rmdir { path: b"/dir" }),
        0
    );
    assert!(handler.fs.inactive.is_empty());
    handler.close(7).expect("close");
    assert_eq!(handler.fs.inactive, vec![DIR]);
}

#[test]
fn rename_replacement_retires_the_target_after_its_last_open() {
    let mut handler = FsHandler::new(FakeFs::writable());
    open(&mut handler, 7, "/file", OpenFlags::READ);
    assert_eq!(
        call_status(
            &mut handler,
            7,
            Call::Rename {
                from: b"/file",
                to: b"/other",
            }
        ),
        0
    );
    assert!(handler.fs.inactive.is_empty());
    handler.close(7).expect("close");
    assert_eq!(handler.fs.inactive, vec![FILE]);
}

#[test]
fn fallocate_requires_a_writable_descriptor() {
    let mut handler = opened();
    let request = CallRequest::new(Call::Fallocate {
        offset: 0,
        len: 4096,
    });
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call_with_credentials(7, &encoded[..length], &mut response, &ctx().credentials)
        .expect("call");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("response"),
        CallResponse::Status(-i32::from(Errno::EBADF.0))
    );
}

#[test]
fn open_bytes_accepts_an_invalid_utf8_name() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.expect_open(7, b"");
    let flags = OpenFlags::from_linux(O_CREAT | O_RDWR).expect("flags");
    let opened = handler
        .open_bytes(b"/\xff", flags, 0o644, &ctx())
        .expect("byte open");
    assert!(matches!(opened, Opened::File(7)));
    assert_eq!(handler.fs.created_files, vec![b"/\xff".to_vec()]);
}

fn fake_mint(cookie: u64, _flags: u32) -> Result<Handle, Errno> {
    Ok(Handle(100 + u32::try_from(cookie).unwrap_or(0)))
}

fn fsnode(
    handler: &mut FsHandler<FakeFs>,
    request: FsNode<'_>,
) -> Result<(FsNodeReply, Vec<u8>, Option<Handle>), Errno> {
    fsnode_with(handler, request, ctx())
}

fn fsnode_with(
    handler: &mut FsHandler<FakeFs>,
    request: FsNode<'_>,
    ctx: Ctx,
) -> Result<(FsNodeReply, Vec<u8>, Option<Handle>), Errno> {
    let mut encoded = [0u8; 256];
    let length = request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
    let mut response = [0u8; 512];
    let out = handler
        .fsnode_out(&encoded[..length], &mut response, &ctx)
        .map_err(handler_error)?;
    let reply = FsNodeReply::decode(&response[..36]).map_err(|_| Errno::EPROTO)?;
    let link_len = usize::try_from(reply.length).unwrap_or(0);
    Ok((reply, response[36..36 + link_len].to_vec(), out.attach))
}

#[test]
fn fsnode_root_child_open_final_and_invalid_name() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.mint = fake_mint;
    let (root, _, _) = fsnode(&mut handler, FsNode::Root { flags: 0 }).unwrap();
    assert_eq!(root.reference, u64::from(ROOT));
    assert_eq!(root.kind, u16::from(DT_DIR));

    let (child, _, _) = fsnode(
        &mut handler,
        FsNode::Child {
            dir_ref: u64::from(ROOT),
            need_link: false,
            name: b"file",
        },
    )
    .unwrap();
    assert_eq!(child.reference, u64::from(FILE));
    assert_eq!(child.kind, u16::from(DT_REG));

    let (parent, _, _) = fsnode(
        &mut handler,
        FsNode::Parent {
            dir_ref: u64::from(DIR),
        },
    )
    .unwrap();
    assert_eq!(parent.reference, u64::from(ROOT));

    let (_, _, attach) = fsnode(
        &mut handler,
        FsNode::OpenFinal {
            parent: u64::from(ROOT),
            expected: u64::from(FILE),
            wire_flags: OpenFlags::READ.to_wire(),
            mode: 0,
            requires_dir: false,
            name: b"file",
        },
    )
    .unwrap();
    let attach = attach.expect("ofd");
    let cookie = u64::from(attach.0 - 100);
    let mut data = [0u8; 6];
    assert_eq!(handler.pread(cookie, 0, &mut data).unwrap(), 6);
    assert_eq!(&data, b"hello\n");

    let (_, _, attach) = fsnode(
        &mut handler,
        FsNode::OpenFinal {
            parent: u64::from(ROOT),
            expected: EXPECT_MISSING,
            wire_flags: OpenFlags::from_linux(O_CREAT | O_RDWR).unwrap().to_wire(),
            mode: 0o644,
            requires_dir: false,
            name: b"\xff",
        },
    )
    .unwrap();
    assert!(attach.is_some());
    assert_eq!(handler.fs.created_files, vec![b"\xff".to_vec()]);
}

fn handler_error(error: HandlerError) -> Errno {
    match error {
        HandlerError::Errno(error) => error,
        HandlerError::Defer(_) => Errno::EAGAIN,
    }
}

#[test]
fn path_final_lstat_uses_the_pinned_parent_and_expected_binding() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.mint = fake_mint;
    let request = CallRequest::new(Call::Lstat { path: b"file" });
    let mut encoded = [0u8; 640];
    let request_len = request.encode(&mut encoded).expect("encode");
    let (reply, body, _) = fsnode(
        &mut handler,
        FsNode::PathFinal {
            parent: u64::from(ROOT),
            expected: u64::from(FILE),
            second: EXPECT_MISSING,
            second_parent: 0,
            root: 0,
            name: b"file",
            second_name: b"",
            request: &encoded[..request_len],
        },
    )
    .expect("path final");
    assert_eq!(reply.reference, u64::from(FILE));
    assert_eq!(body.len(), usize::try_from(reply.length).unwrap());
    match CallResponse::decode(request.op(), &body).expect("response") {
        CallResponse::Stat { status: 0, stat } => {
            assert_eq!(stat.ino, u64::from(FILE));
            assert_eq!(stat.mode & S_IFMT, S_IFREG);
        }
        other => panic!("unexpected response: {other:?}"),
    }
}

#[test]
fn path_final_unlink_and_rmdir_use_the_pinned_binding() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.mint = fake_mint;
    let unlink = CallRequest::new(Call::Unlink { path: b"file" });
    let mut encoded = [0u8; 640];
    let length = unlink.encode(&mut encoded).expect("encode unlink");
    let (_, body, _) = fsnode(
        &mut handler,
        FsNode::PathFinal {
            parent: u64::from(ROOT),
            expected: u64::from(FILE),
            second: EXPECT_MISSING,
            second_parent: 0,
            root: 0,
            name: b"file",
            second_name: b"",
            request: &encoded[..length],
        },
    )
    .expect("unlink path final");
    match CallResponse::decode(unlink.op(), &body).expect("unlink response") {
        CallResponse::Status(0) => {}
        other => panic!("unexpected unlink response: {other:?}"),
    }
    assert_eq!(handler.fs.unlinked, vec![b"file".to_vec()]);

    let rmdir = CallRequest::new(Call::Rmdir { path: b"dir" });
    let mut encoded = [0u8; 640];
    let length = rmdir.encode(&mut encoded).expect("encode rmdir");
    let (_, body, _) = fsnode(
        &mut handler,
        FsNode::PathFinal {
            parent: u64::from(ROOT),
            expected: u64::from(DIR),
            second: EXPECT_MISSING,
            second_parent: 0,
            root: 0,
            name: b"dir",
            second_name: b"",
            request: &encoded[..length],
        },
    )
    .expect("rmdir path final");
    match CallResponse::decode(rmdir.op(), &body).expect("rmdir response") {
        CallResponse::Status(0) => {}
        other => panic!("unexpected rmdir response: {other:?}"),
    }
    assert_eq!(handler.fs.rmdirs, vec![b"dir".to_vec()]);
}

fn path_final_status(
    handler: &mut FsHandler<FakeFs>,
    call: Call<'_>,
    expected: u64,
    name: &[u8],
    root: u64,
    ctx: Ctx,
) -> Result<i32, Errno> {
    let request = CallRequest::new(call);
    let op = request.op();
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
    let record = FsNode::PathFinal {
        parent: u64::from(ROOT),
        expected,
        second: EXPECT_MISSING,
        second_parent: 0,
        root,
        name,
        second_name: b"",
        request: &encoded[..length],
    };
    let (_, body, _) = fsnode_with(handler, record, ctx)?;
    match CallResponse::decode(op, &body).map_err(|_| Errno::EPROTO)? {
        CallResponse::Status(status) => Ok(status),
        _ => Err(Errno::EPROTO),
    }
}

#[test]
fn path_final_metadata_checks_owner_authority() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.mint = fake_mint;

    // The file is owned by uid 1000. The owner may chmod/chown(no-op)/utimens.
    let mut owner = ctx();
    owner.credentials.euid = 1000;
    owner.credentials.gid = 100;
    owner.credentials.egid = 100;

    assert_eq!(
        path_final_status(
            &mut handler,
            Call::Chmod {
                mode: 0o600,
                path: b"file",
            },
            u64::from(FILE),
            b"file",
            0,
            owner,
        ),
        Ok(0)
    );
    assert_eq!(handler.fs.chmods, vec![(FILE, 0o600)]);

    assert_eq!(
        path_final_status(
            &mut handler,
            Call::Chown {
                uid: u32::MAX,
                gid: u32::MAX,
                path: b"file",
            },
            u64::from(FILE),
            b"file",
            0,
            owner,
        ),
        Ok(0)
    );
    assert_eq!(handler.fs.chowns, vec![(FILE, u32::MAX, u32::MAX)]);

    assert_eq!(
        path_final_status(
            &mut handler,
            Call::Utimens {
                path: b"file",
                atime: SetTime::Set(111),
                mtime: SetTime::Set(222),
                follow: true,
            },
            u64::from(FILE),
            b"file",
            0,
            owner,
        ),
        Ok(0)
    );
    assert_eq!(handler.fs.utimens, vec![(FILE, Some(111), Some(222))]);

    // A different non-root uid is denied before any mutation.
    let mut other = ctx();
    other.credentials.euid = 2000;
    other.credentials.egid = 100;
    assert_eq!(
        path_final_status(
            &mut handler,
            Call::Chmod {
                mode: 0o777,
                path: b"file",
            },
            u64::from(FILE),
            b"file",
            0,
            other,
        ),
        Err(Errno::EPERM)
    );
    assert_eq!(handler.fs.chmods.len(), 1);
}

#[test]
fn legacy_chmod_checks_owner_authority() {
    let mut handler = FsHandler::new(FakeFs::writable());
    let mut other = ctx();
    other.credentials.euid = 2000;
    other.credentials.egid = 100;
    handler.expect_open(1, b"/file");
    match handler.open_with("/file", OpenFlags::READ, 0, &other) {
        Ok(Opened::File(1)) => {}
        other => panic!("open: {other:?}"),
    }
    let request = CallRequest::new(Call::Chmod {
        mode: 0o777,
        path: b"/file",
    });
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).expect("encode chmod");
    let mut response = [0u8; 64];
    let written = handler
        .call_with_credentials(1, &encoded[..length], &mut response, &other.credentials)
        .expect("chmod call");
    match CallResponse::decode(request.op(), &response[..written]).expect("decode") {
        CallResponse::Status(status) => assert_eq!(status, -i32::from(Errno::EPERM.0)),
        other => panic!("unexpected chmod response: {other:?}"),
    }
    assert!(handler.fs.chmods.is_empty());
}

fn path_final_pair_status(
    handler: &mut FsHandler<FakeFs>,
    call: Call<'_>,
    parent: u64,
    expected: u64,
    name: &[u8],
    second: u64,
    second_parent: u64,
    second_name: &[u8],
    ctx: Ctx,
) -> Result<i32, Errno> {
    let request = CallRequest::new(call);
    let op = request.op();
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
    let record = FsNode::PathFinal {
        parent,
        expected,
        second,
        second_parent,
        root: 0,
        name,
        second_name,
        request: &encoded[..length],
    };
    let (_, body, _) = fsnode_with(handler, record, ctx)?;
    match CallResponse::decode(op, &body).map_err(|_| Errno::EPROTO)? {
        CallResponse::Status(status) => Ok(status),
        _ => Err(Errno::EPROTO),
    }
}

#[test]
fn path_final_rename_and_link_use_pinned_operands() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.mint = fake_mint;

    // Rename: source pinned to the observed inode, destination missing.
    assert_eq!(
        path_final_pair_status(
            &mut handler,
            Call::Rename {
                from: b"file",
                to: b"other",
            },
            u64::from(ROOT),
            u64::from(FILE),
            b"file",
            EXPECT_MISSING,
            u64::from(ROOT),
            b"other",
            ctx(),
        ),
        Ok(0)
    );
    assert_eq!(
        handler.fs.renames,
        vec![(ROOT, b"file".to_vec(), ROOT, b"other".to_vec())]
    );

    // Link: new name pinned missing, target pinned by ref.
    assert_eq!(
        path_final_pair_status(
            &mut handler,
            Call::Link {
                path: b"hard",
                target: b"file",
            },
            u64::from(ROOT),
            EXPECT_MISSING,
            b"hard",
            u64::from(FILE),
            0,
            b"",
            ctx(),
        ),
        Ok(0)
    );
    assert_eq!(handler.fs.links, vec![(ROOT, b"hard".to_vec(), FILE)]);

    // An existing destination is EEXIST before any mutation.
    assert_eq!(
        path_final_pair_status(
            &mut handler,
            Call::Link {
                path: b"file",
                target: b"file",
            },
            u64::from(ROOT),
            u64::from(FILE),
            b"file",
            u64::from(FILE),
            0,
            b"",
            ctx(),
        ),
        Err(Errno::EEXIST)
    );
    assert_eq!(handler.fs.links.len(), 1);

    // A stale source binding is ESTALE before any mutation.
    assert_eq!(
        path_final_pair_status(
            &mut handler,
            Call::Rename {
                from: b"file",
                to: b"other",
            },
            u64::from(ROOT),
            u64::from(DIR),
            b"file",
            EXPECT_MISSING,
            u64::from(ROOT),
            b"other",
            ctx(),
        ),
        Err(Errno::ESTALE)
    );
    assert_eq!(handler.fs.renames.len(), 1);
}

#[test]
fn path_final_refuses_a_node_outside_the_restricted_root() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.mint = fake_mint;
    // DIR is a sibling of FILE (both have ROOT as parent); claiming DIR is the root must refuse
    // a chmod of FILE before any mutation.
    assert_eq!(
        path_final_status(
            &mut handler,
            Call::Chmod {
                mode: 0o600,
                path: b"file",
            },
            u64::from(FILE),
            b"file",
            u64::from(DIR),
            ctx(),
        ),
        Err(Errno::EACCES)
    );
    assert!(handler.fs.chmods.is_empty());
}

#[test]
fn path_final_stale_binding_is_estale_before_mutation() {
    let mut handler = FsHandler::new(FakeFs::writable());
    handler.mint = fake_mint;
    // The parent/name now resolves to FILE, but the broker's binding says DIR. The provider
    // must reject before chmod/unlink touches anything; this is the forced-binding-replacement
    // control at the provider dispatch boundary.
    assert_eq!(
        path_final_status(
            &mut handler,
            Call::Chmod {
                mode: 0o600,
                path: b"file",
            },
            u64::from(DIR),
            b"file",
            0,
            ctx(),
        ),
        Err(Errno::ESTALE)
    );
    assert!(handler.fs.chmods.is_empty());
    assert_eq!(
        path_final_status(
            &mut handler,
            Call::Unlink { path: b"file" },
            u64::from(DIR),
            b"file",
            0,
            ctx(),
        ),
        Err(Errno::ESTALE)
    );
    assert!(handler.fs.unlinked.is_empty());
}

#[test]
fn a_live_reference_is_stable_while_pinned_and_changes_after_reuse() {
    let mut handler = FsHandler::new(FakeFs::new());
    let first = handler.live_reference(FILE).expect("first reference");
    assert_ne!(first, 0, "a live reference is nonzero");
    assert_eq!(
        u32::try_from(first & 0xffff_ffff).expect("inode bits"),
        FILE,
        "the low half remains the provider inode"
    );
    assert_eq!(
        handler.live_reference(FILE).expect("same reference"),
        first,
        "the same live node keeps its reference"
    );

    handler.reference(FILE).expect("pin one");
    handler.reference(FILE).expect("pin two");
    handler.dereference(FILE);
    assert_eq!(
        handler.live_reference(FILE).expect("still pinned"),
        first,
        "one surviving pin keeps the incarnation"
    );
    handler.dereference(FILE);
    let reused = handler.live_reference(FILE).expect("new reference");
    assert_ne!(
        reused, first,
        "after the last pin a reused inode gets a new incarnation"
    );
}
