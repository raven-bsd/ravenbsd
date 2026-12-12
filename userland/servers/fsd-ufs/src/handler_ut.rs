// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Handler tests over a small scripted filesystem.

use alloc::vec;
use alloc::vec::Vec;

use raven_abi::types::Handle;
use raven_proto_fs::{
    Call, CallRequest, CallResponse, Credentials, DT_REG, DirEntry, DirEntryHeader, MAX_PATH,
    S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat, StatFs,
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
    created_file: Option<(u16, u32, u32)>,
    reserved: Vec<(u32, u64, u64)>,
    unlinked: Vec<u32>,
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
            created_file: None,
            reserved: Vec::new(),
            unlinked: Vec::new(),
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
        _path: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
        _exclusive: bool,
    ) -> Result<u32, Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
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
        self.unlinked.push(FILE);
        Ok(FILE)
    }

    fn rmdir(&mut self, _path: &[u8]) -> Result<u32, Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.unlinked.push(DIR);
        Ok(DIR)
    }

    fn rename(&mut self, _from: &[u8], _to: &[u8]) -> Result<Option<u32>, Errno> {
        if !self.writable {
            return Err(Errno::EROFS);
        }
        self.unlinked.push(FILE);
        Ok(Some(FILE))
    }

    fn inactive(&mut self, ino: u32) -> Result<(), Errno> {
        self.unlinked.retain(|item| *item != ino);
        self.inactive.push(ino);
        Ok(())
    }

    fn is_unlinked(&mut self, ino: u32) -> Result<bool, Errno> {
        Ok(self.unlinked.contains(&ino))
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
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; MAX_PATH + 8];
    let length = handler
        .call(7, &encoded[..length], &mut response)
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
        let mut encoded = [0u8; 64];
        let length = request.encode(&mut encoded).expect("encode");
        let mut response = [0u8; MAX_PATH + 8];
        let length = handler
            .call(7, &encoded[..length], &mut response)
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
    let mut encoded = [0u8; 64];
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
            .call(7, &encoded[..length], &mut response)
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
        .call(7, &encoded[..length], &mut response)
        .expect("call");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("response"),
        CallResponse::Status(-i32::from(Errno::EBADF.0))
    );

    let request = CallRequest::new(Call::Sync);
    let length = request.encode(&mut encoded).expect("encode");
    let length = handler
        .call(7, &encoded[..length], &mut response)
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
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call(7, &encoded[..length], &mut response)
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
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call(7, &encoded[..length], &mut response)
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
            .call(7, &encoded[..length], &mut response)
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
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call(7, &encoded[..length], &mut response)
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
        .call(file, &encoded[..length], &mut response)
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
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let length = handler
        .call(7, &encoded[..length], &mut response)
        .expect("call");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("response"),
        CallResponse::Status(-i32::from(Errno::EBADF.0))
    );
}

fn raw_request(op: u16, flags: u32) -> Vec<u8> {
    let mut request = vec![0u8; raven_proto_fs::CALL_HEADER_LEN];
    request[..2].copy_from_slice(&raven_proto_fs::VERSION.to_le_bytes());
    request[2..4].copy_from_slice(&op.to_le_bytes());
    request[4..8].copy_from_slice(&flags.to_le_bytes());
    request
}

fn raw_call(handler: &mut FsHandler<FakeFs>, file: u64, op: u16, flags: u32) -> (usize, Vec<u8>) {
    let request = raw_request(op, flags);
    let mut response = [0u8; 8];
    let length = handler
        .call(file, &request, &mut response)
        .expect("raw call");
    (length, response[..length].to_vec())
}

#[test]
fn append_flag_round_trips_and_owns_the_append_position() {
    let mut fs = FakeFs::writable();
    fs.data.clear();
    let mut handler = FsHandler::new(fs);
    open(&mut handler, 7, "/file", OpenFlags::WRITE);

    let (length, response) = raw_call(&mut handler, 7, 26, 1);
    assert_eq!(length, 4);
    assert_eq!(
        CallResponse::decode(raven_proto_fs::OP_SYNC, &response).expect("status"),
        CallResponse::Status(0)
    );
    let (length, response) = raw_call(&mut handler, 7, 27, 0);
    assert_eq!(length, 8);
    assert_eq!(&response[..4], &0i32.to_le_bytes());
    assert_eq!(&response[4..], &1u32.to_le_bytes());

    assert_eq!(handler.write(7, 0, b"ab").expect("append write"), 2);
    assert_eq!(handler.fs.data, b"ab");

    let (_, response) = raw_call(&mut handler, 7, 26, 0);
    assert_eq!(&response, &0i32.to_le_bytes());
    let (_, response) = raw_call(&mut handler, 7, 27, 0);
    assert_eq!(&response[4..], &0u32.to_le_bytes());
    handler.seek(7, 0, 0).expect("rewind");
    assert_eq!(handler.write(7, 0, b"c").expect("write"), 1);
    assert_eq!(handler.fs.data, b"cb");
}

#[test]
fn append_status_rejects_reserved_bits() {
    let mut fs = FakeFs::writable();
    fs.data.clear();
    let mut handler = FsHandler::new(fs);
    open(&mut handler, 7, "/file", OpenFlags::WRITE);
    let (length, response) = raw_call(&mut handler, 7, 26, 2);
    assert_eq!(length, 4);
    assert_eq!(
        i32::from_le_bytes(response[..4].try_into().expect("status")),
        -i32::from(Errno::EINVAL.0)
    );
}

#[test]
fn call_sync_flushes_only_the_open_inode_and_reports_failure() {
    let mut handler = FsHandler::new(FakeFs::writable());
    open(&mut handler, 7, "/file", OpenFlags::WRITE);
    let request = CallRequest::new(Call::Sync);
    let mut encoded = [0u8; 32];
    let encoded_len = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 8];
    let length = handler
        .call(7, &encoded[..encoded_len], &mut response)
        .expect("sync");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("status"),
        CallResponse::Status(0)
    );
    assert_eq!(handler.fs.fsyncs, vec![FILE]);
    assert_eq!(handler.fs.sync_calls, 1);

    handler.fs.sync_error = Some(Errno::EIO);
    let mut response = [0u8; 8];
    let length = handler
        .call(7, &encoded[..encoded_len], &mut response)
        .expect("sync failure");
    assert_eq!(
        CallResponse::decode(request.op(), &response[..length]).expect("status"),
        CallResponse::Status(-i32::from(Errno::EIO.0))
    );
    assert_eq!(handler.fs.fsyncs, vec![FILE, FILE]);
}
