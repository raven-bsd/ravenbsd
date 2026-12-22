// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the ramfs handler and its S11 dispatch.

use super::*;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use raven_abi::types::{Handle, Rights};
use raven_ipc::protocol::{Opcode, SchemePacket};
use raven_proto_fs::{
    DT_DIR, DT_FIFO, DT_LNK, DT_REG, DirEntryIter, EXPECT_MISSING, FSNODE_FLAG_LINK,
    FSNODE_FLAG_OFD, FsNode, FsNodeReply,
};
use raven_scheme::testing::FakeKernel;
use raven_scheme::{HandlerError, Packet, Server};

use crate::fifo::FifoBackend;

const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;
const O_TRUNC: u32 = 0o1000;
const O_APPEND: u32 = 0o2000;
const O_DIRECTORY: u32 = 0o200000;
const O_NOFOLLOW: u32 = 0o400000;
const O_NONBLOCK: u32 = 0x4;

fn flags(linux: u32) -> OpenFlags {
    OpenFlags::from_linux(linux).expect("valid flags")
}

fn append_control(
    handler: &mut RamfsHandler,
    file: u64,
    op: u16,
    flags: u32,
) -> Result<Vec<u8>, Errno> {
    let mut request = [0u8; raven_proto_fs::CALL_HEADER_LEN];
    request[..2].copy_from_slice(&raven_proto_fs::VERSION.to_le_bytes());
    request[2..4].copy_from_slice(&op.to_le_bytes());
    request[4..8].copy_from_slice(&flags.to_le_bytes());
    let mut response = [0u8; 8];
    let reply = handler
        .call_with(file, &request, &mut response, &ctx())
        .map_err(handler_error)?;
    Ok(response[..reply.written].to_vec())
}

#[test]
fn libc_append_status_probe_does_not_prevent_sshd_readiness_log_write() {
    let mut handler = RamfsHandler::new(|| 0);
    let file = open(
        &mut handler,
        1,
        "/sshd.log",
        flags(O_WRONLY | O_CREAT | O_APPEND),
    )
    .unwrap();
    // Platform::write sets the provider append flag before writing an O_APPEND OFD.
    assert_eq!(append_control(&mut handler, file, 26, 1), Ok(vec![0; 4]));
    let ready = b"Server listening on 0.0.0.0 port 22.\r\n";
    assert_eq!(write(&mut handler, file, ready), Ok(ready.len()));
    let reader = open(&mut handler, 2, "/sshd.log", flags(O_RDONLY)).unwrap();
    let mut bytes = [0u8; 128];
    assert_eq!(read(&mut handler, reader, &mut bytes), Ok(ready.len()));
    assert_eq!(&bytes[..ready.len()], ready);
}

#[test]
fn append_status_is_shared_by_dup_but_does_not_change_access_or_independent_opens() {
    let mut handler = RamfsHandler::new(|| 0);
    let file = open(&mut handler, 1, "/log", flags(O_WRONLY | O_CREAT)).unwrap();
    write(&mut handler, file, b"start").unwrap();
    let duplicate = dup(&mut handler, file).unwrap();
    let independent = open(&mut handler, 2, "/log", flags(O_RDONLY)).unwrap();
    assert_eq!(
        append_control(&mut handler, duplicate, 26, 1),
        Ok(vec![0; 4])
    );
    assert_eq!(
        append_control(&mut handler, file, 27, 0),
        Ok(vec![0, 0, 0, 0, 1, 0, 0, 0])
    );
    assert_eq!(
        append_control(&mut handler, independent, 27, 0),
        Ok(vec![0; 8])
    );
    seek(&mut handler, file, 0, 0).unwrap();
    write(&mut handler, duplicate, b"+").unwrap();
    assert_eq!(seek(&mut handler, file, 0, 1), Ok(6));
    append_control(&mut handler, duplicate, 26, 0).unwrap();
    assert_eq!(append_control(&mut handler, file, 27, 0), Ok(vec![0; 8]));
    seek(&mut handler, file, 0, 0).unwrap();
    write(&mut handler, file, b"S").unwrap();
    append_control(&mut handler, independent, 26, 1).unwrap();
    assert_eq!(
        write(&mut handler, independent, b"forbidden"),
        Err(Errno::EBADF)
    );
    let mut bytes = [0u8; 8];
    assert_eq!(read(&mut handler, independent, &mut bytes), Ok(6));
    assert_eq!(&bytes[..6], b"Start+");
}

#[test]
fn append_control_rejects_bad_flags_bad_handles_and_short_replies_without_mutation() {
    let mut handler = RamfsHandler::new(|| 0);
    let file = open(&mut handler, 1, "/log", flags(O_WRONLY | O_CREAT)).unwrap();
    let invalid = append_control(&mut handler, file, 26, 2).unwrap();
    assert_eq!(invalid, (-i32::from(Errno::EINVAL.0)).to_le_bytes());
    assert_eq!(append_control(&mut handler, 999, 26, 1), Err(Errno::EBADF));
    let mut request = [0u8; raven_proto_fs::CALL_HEADER_LEN];
    request[..2].copy_from_slice(&raven_proto_fs::VERSION.to_le_bytes());
    request[2..4].copy_from_slice(&26u16.to_le_bytes());
    request[4..8].copy_from_slice(&1u32.to_le_bytes());
    assert!(handler.call(file, &request, &mut [0u8; 3]).is_err());
    assert_eq!(append_control(&mut handler, file, 27, 0), Ok(vec![0; 8]));
    request[8] = 1;
    let mut response = [0u8; 4];
    assert_eq!(handler.call(file, &request, &mut response).unwrap(), 4);
    assert_eq!(response, (-i32::from(Errno::EINVAL.0)).to_le_bytes());
    assert_eq!(append_control(&mut handler, file, 27, 0), Ok(vec![0; 8]));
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

fn open(handler: &mut RamfsHandler, id: u64, path: &str, flags: OpenFlags) -> Result<u64, Errno> {
    handler.expect_open(id, path);
    match handler.open_with(path, flags, 0, &ctx()) {
        Ok(Opened::File(file)) => Ok(file),
        Ok(Opened::Attach(_) | Opened::AttachMasked(..)) => Err(Errno::EIO),
        Err(HandlerError::Errno(error)) => Err(error),
        Err(HandlerError::Defer(_)) => Err(Errno::EAGAIN),
    }
}

fn read(handler: &mut RamfsHandler, file: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
    handler.read(file, 0, buffer).map_err(handler_error)
}

fn write(handler: &mut RamfsHandler, file: u64, data: &[u8]) -> Result<usize, Errno> {
    handler.write(file, 0, data).map_err(handler_error)
}

fn close(handler: &mut RamfsHandler, file: u64) -> Result<(), Errno> {
    handler.close(file).map_err(handler_error)
}

fn dup(handler: &mut RamfsHandler, file: u64) -> Result<u64, Errno> {
    handler.dup(file).map_err(handler_error)
}

fn handler_error(error: HandlerError) -> Errno {
    match error {
        HandlerError::Errno(error) => error,
        HandlerError::Defer(_) => Errno::EAGAIN,
    }
}

fn call(handler: &mut RamfsHandler, file: u64, request: Call<'_>) -> Result<(u16, Vec<u8>), Errno> {
    let request = CallRequest::new(request);
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
    let mut response = [0u8; 640];
    let written = handler
        .call(file, &encoded[..length], &mut response)
        .map_err(handler_error)?;
    Ok((request.op(), response[..written].to_vec()))
}

fn call_status(handler: &mut RamfsHandler, file: u64, request: Call<'_>) -> Result<(), Errno> {
    let (op, response) = call(handler, file, request)?;
    match CallResponse::decode(op, &response).map_err(|_| Errno::EPROTO)? {
        CallResponse::Status(0) => Ok(()),
        CallResponse::Status(status) => Err(errno_from_status(status)),
        _ => Err(Errno::EPROTO),
    }
}

fn errno_from_status(status: i32) -> Errno {
    if (-4095..0).contains(&status) {
        Errno(u16::try_from(-status).unwrap_or(Errno::EIO.0))
    } else {
        Errno::EIO
    }
}

fn root(handler: &mut RamfsHandler) -> u64 {
    open(handler, 1, "", flags(O_RDONLY)).expect("root")
}

#[test]
fn create_write_read_round_trip() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "a", flags(O_RDWR | O_CREAT)).expect("open");
    assert_eq!(write(&mut handler, file, b"hello").expect("write"), 5);
    let reader = open(&mut handler, 11, "a", flags(O_RDONLY)).expect("reader");
    let mut data = [0u8; 5];
    assert_eq!(read(&mut handler, reader, &mut data).expect("read"), 5);
    assert_eq!(&data, b"hello");
    assert_eq!(handler.fstat(file).expect("stat").size, 5);
    close(&mut handler, reader).expect("close reader");
    close(&mut handler, file).expect("close");
}

#[test]
fn create_applies_the_requested_mode() {
    let mut handler = RamfsHandler::new(|| 1000);
    handler.expect_open(10, "m");
    let opened = handler
        .open_with("m", flags(O_RDWR | O_CREAT), 0o600, &ctx())
        .expect("create");
    let Opened::File(file) = opened else {
        panic!("create must open a file");
    };
    assert_eq!(handler.fstat(file).expect("stat").mode & 0o7777, 0o600);
}

#[test]
fn create_applies_the_caller_umask() {
    let mut handler = RamfsHandler::new(|| 1000);
    handler.expect_open(10, "umasked");
    let mut ctx = ctx();
    ctx.credentials.umask = 0o027;
    let opened = handler
        .open_with("umasked", flags(O_RDWR | O_CREAT), 0o666, &ctx)
        .expect("create");
    let Opened::File(file) = opened else {
        panic!("create must open a file");
    };
    assert_eq!(handler.fstat(file).expect("stat").mode & 0o7777, 0o640);
}

#[test]
fn create_uses_the_authenticated_owner() {
    let mut handler = RamfsHandler::new(|| 1000);
    handler
        .fs
        .mkdir_at_owned(ROOT_INO, "home", 0o755, 1000, 1000, 0)
        .expect("home");
    handler.expect_open(10, "home/owned");
    let mut ctx = ctx();
    ctx.credentials.euid = 1000;
    ctx.credentials.egid = 1000;
    let opened = handler
        .open_with("home/owned", flags(O_RDWR | O_CREAT), 0o644, &ctx)
        .expect("create");
    let Opened::File(file) = opened else {
        panic!("create must open a file");
    };
    let stat = handler.fstat(file).expect("stat");
    assert_eq!((stat.uid, stat.gid), (1000, 1000));
}

#[test]
fn exclusive_create_fails_the_second_time() {
    let mut handler = RamfsHandler::new(|| 1000);
    let flags = flags(O_RDWR | O_CREAT | O_EXCL);
    let first = open(&mut handler, 10, "x", flags).expect("first");
    close(&mut handler, first).expect("close");
    assert_eq!(open(&mut handler, 11, "x", flags), Err(Errno::EEXIST));
}

#[test]
fn truncate_clears_the_file() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "t", flags(O_RDWR | O_CREAT)).expect("open");
    write(&mut handler, file, b"data").expect("write");
    let file = open(&mut handler, 11, "t", flags(O_WRONLY | O_TRUNC)).expect("trunc");
    assert_eq!(handler.fstat(file).expect("stat").size, 0);
    close(&mut handler, file).expect("close");
}

#[test]
fn append_from_two_descriptions() {
    let mut handler = RamfsHandler::new(|| 1000);
    let create = flags(O_WRONLY | O_CREAT);
    let created = open(&mut handler, 10, "a", create).expect("create");
    close(&mut handler, created).expect("close create");
    let append = flags(O_WRONLY | O_APPEND);
    let first = open(&mut handler, 12, "a", append).expect("append 1");
    let second = open(&mut handler, 13, "a", append).expect("append 2");
    write(&mut handler, first, b"one").expect("one");
    write(&mut handler, second, b"two").expect("two");
    let reader = open(&mut handler, 14, "a", flags(O_RDONLY)).expect("read");
    let mut data = [0u8; 6];
    assert_eq!(read(&mut handler, reader, &mut data).expect("read"), 6);
    assert_eq!(&data, b"onetwo");
}

#[test]
fn directory_flag_on_a_file_is_enotdir() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "f", flags(O_RDWR | O_CREAT)).expect("open");
    close(&mut handler, file).expect("close");
    assert_eq!(
        open(&mut handler, 11, "f", flags(O_RDONLY | O_DIRECTORY)),
        Err(Errno::ENOTDIR)
    );
}

#[test]
fn nofollow_rejects_a_final_symlink() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Symlink {
            path: b"link",
            target: b"file",
        },
    )
    .expect("symlink");
    assert_eq!(
        open(&mut handler, 11, "link", flags(O_RDONLY | O_NOFOLLOW)),
        Err(Errno::ELOOP)
    );
    // Intermediate symlinks still follow; not exercised here.
}

#[test]
fn unknown_ids_are_ebadf() {
    let mut handler = RamfsHandler::new(|| 1000);
    assert_eq!(read(&mut handler, 99, &mut [0; 4]), Err(Errno::EBADF));
    assert_eq!(write(&mut handler, 99, b"x"), Err(Errno::EBADF));
    assert_eq!(close(&mut handler, 99), Err(Errno::EBADF));
    assert_eq!(dup(&mut handler, 99), Err(Errno::EBADF));
    assert!(handler.fstat(99).is_err());
    assert!(handler.call(99, &[], &mut [0; 4]).is_err());
}

#[test]
fn dup_shares_the_cursor_and_first_close_keeps_the_ofd() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "d", flags(O_RDWR | O_CREAT)).expect("open");
    write(&mut handler, file, b"abcdef").expect("write");
    let file = open(&mut handler, 11, "d", flags(O_RDONLY)).expect("reenopen");
    let mut first = [0u8; 3];
    assert_eq!(read(&mut handler, file, &mut first).expect("read 1"), 3);
    let duplicate = dup(&mut handler, file).expect("dup");
    assert_eq!(duplicate, file);
    close(&mut handler, file).expect("first close");
    let mut rest = [0u8; 3];
    assert_eq!(read(&mut handler, duplicate, &mut rest).expect("read 2"), 3);
    assert_eq!(&rest, b"def");
    close(&mut handler, duplicate).expect("last close");
    assert_eq!(read(&mut handler, duplicate, &mut rest), Err(Errno::EBADF));
}

#[test]
fn unlinked_file_survives_until_the_last_reference() {
    let mut handler = RamfsHandler::new(|| 1000);
    let first = open(&mut handler, 10, "u", flags(O_RDWR | O_CREAT)).expect("first");
    write(&mut handler, first, b"data").expect("write");
    let second = open(&mut handler, 11, "u", flags(O_RDONLY)).expect("second");
    let ino = handler.fs.lookup("u").expect("lookup");
    let root = root(&mut handler);
    call_status(&mut handler, root, Call::Unlink { path: b"/u" }).expect("unlink");
    assert!(handler.fs.is_unlinked(ino));
    close(&mut handler, first).expect("first close");
    assert!(handler.fs.stat(ino).is_ok());
    let mut data = [0u8; 4];
    assert_eq!(read(&mut handler, second, &mut data).expect("read"), 4);
    assert_eq!(&data, b"data");
    close(&mut handler, second).expect("last close");
    assert!(handler.fs.stat(ino).is_err());
}

#[test]
fn open_budget_is_emfile_and_recovers() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: b"many",
        },
    )
    .expect("mkdir");
    close(&mut handler, root).expect("close root");
    for index in 0..MAX_OPEN_FILES {
        open(&mut handler, 10 + index as u64, "many", flags(O_RDONLY)).expect("open");
    }
    assert_eq!(
        open(&mut handler, 9999, "many", flags(O_RDONLY)),
        Err(Errno::EMFILE)
    );
    for index in 0..MAX_OPEN_FILES {
        close(&mut handler, 10 + index as u64).expect("close");
    }
    assert!(open(&mut handler, 9999, "many", flags(O_RDONLY)).is_ok());
}

#[test]
fn nonzero_offsets_are_rejected() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "o", flags(O_RDWR | O_CREAT)).expect("open");
    assert_eq!(
        handler.read(file, 1, &mut [0; 4]).map_err(handler_error),
        Err(Errno::EINVAL)
    );
    assert_eq!(
        handler.write(file, 1, b"x").map_err(handler_error),
        Err(Errno::EINVAL)
    );
}

#[test]
fn directory_mutation_invalidates_an_open_cursor() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: b"d",
        },
    )
    .expect("mkdir");
    handler.fs.create_file_at(2, "a", 0o644, 1000).expect("a");
    handler.fs.create_file_at(2, "b", 0o644, 1000).expect("b");
    let dir = open(&mut handler, 11, "d", flags(O_RDONLY)).expect("open dir");
    let mut buffer = [0u8; 64];
    assert!(read(&mut handler, dir, &mut buffer).expect("first read") > 0);
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: b"d/c",
        },
    )
    .expect("mkdir c");
    assert_eq!(read(&mut handler, dir, &mut buffer), Err(Errno::EINVAL));
}

#[test]
fn small_directory_buffers_are_einval() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: b"d",
        },
    )
    .expect("mkdir");
    handler.fs.create_file_at(2, "a", 0o644, 1000).expect("a");
    let dir = open(&mut handler, 11, "d", flags(O_RDONLY)).expect("open dir");
    assert_eq!(read(&mut handler, dir, &mut [0u8; 8]), Err(Errno::EINVAL));
}

#[test]
fn call_path_operations_and_failures() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: b"d",
        },
    )
    .expect("mkdir");
    call_status(
        &mut handler,
        root,
        Call::Symlink {
            path: b"d/l",
            target: b"a",
        },
    )
    .expect("symlink");
    let (op, response) =
        call(&mut handler, root, Call::Readlink { path: b"d/l" }).expect("readlink");
    match CallResponse::decode(op, &response).expect("decode") {
        CallResponse::Readlink { status: 0, target } => assert_eq!(target, b"a"),
        _ => panic!("bad readlink response"),
    }
    call_status(&mut handler, root, Call::Unlink { path: b"d/l" }).expect("unlink");
    let file = open(&mut handler, 12, "f", flags(O_RDWR | O_CREAT)).expect("create f");
    close(&mut handler, file).expect("close f");
    call_status(
        &mut handler,
        root,
        Call::Chmod {
            mode: 0o600,
            path: b"f",
        },
    )
    .expect("chmod f");
    call_status(&mut handler, root, Call::Rmdir { path: b"d" }).expect("rmdir");
    assert_eq!(
        call_status(
            &mut handler,
            root,
            Call::Mount {
                path: b"/m",
                scheme: b"ramfs:",
                policy: 0,
            }
        ),
        Err(Errno::ENOSYS)
    );
    assert_eq!(
        call_status(&mut handler, root, Call::Umount { path: b"/m" }),
        Err(Errno::ENOSYS)
    );
    assert!(call_status(&mut handler, root, Call::Unlink { path: b"missing" }).is_err());
    assert!(handler.call(root, &[0xff], &mut [0; 4]).is_err());
}

#[test]
fn call_statfs_and_sync_succeed() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    let (op, response) = call(&mut handler, root, Call::Statfs).expect("statfs");
    match CallResponse::decode(op, &response).expect("decode") {
        CallResponse::StatFs { status: 0, statfs } => assert!(statfs.files > 0),
        _ => panic!("bad statfs response"),
    }
    call_status(&mut handler, root, Call::Sync).expect("sync");
}

#[test]
fn truncate_call_on_a_directory_is_eisdir() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: b"d",
        },
    )
    .expect("mkdir");
    let dir = open(&mut handler, 11, "d", flags(O_RDONLY)).expect("open");
    assert_eq!(
        handler.call(dir, &encode_call(Call::Truncate { size: 0 }), &mut [0; 64]),
        Err(Errno::EISDIR.into())
    );
}

#[test]
fn server_dispatch_open_and_close_use_the_fake_kernel() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "ramfs").expect("register");
    let mut handler = RamfsHandler::new(|| 1000);
    handler.expect_open(7, "x");
    let mut packet = SchemePacket::request(Opcode::Open, 1, 7);
    packet.flags = flags(O_RDWR | O_CREAT).to_wire();
    packet.set_path(b"x").expect("path");
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .expect("dispatch open");
    let sent = kernel.sent();
    let response = raven_ipc::protocol::decode(&sent[0]).expect("decode");
    assert_eq!(response.status, 0);
    assert_eq!(response.server_cookie, 7);

    let mut close = SchemePacket::request(Opcode::Close, 2, 7);
    close.server_cookie = 7;
    server
        .dispatch(
            Packet {
                handle: Handle(10),
                packet: close,
            },
            &mut handler,
        )
        .expect("dispatch close");
    assert_eq!(
        raven_ipc::protocol::decode(&kernel.sent()[1])
            .expect("decode")
            .status,
        0
    );
}

#[test]
fn no_pending_open_is_invalid() {
    let mut handler = RamfsHandler::new(|| 1000);
    assert_eq!(
        handler
            .open_with("x", flags(O_RDONLY), 0, &ctx())
            .map_err(handler_error),
        Err(Errno::EINVAL)
    );
}

fn encode_call(call: Call<'_>) -> Vec<u8> {
    let request = CallRequest::new(call);
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).expect("encode");
    encoded[..length].to_vec()
}

fn pread(
    handler: &mut RamfsHandler,
    file: u64,
    offset: u64,
    buffer: &mut [u8],
) -> Result<usize, Errno> {
    handler.pread(file, offset, buffer).map_err(handler_error)
}

fn pwrite(handler: &mut RamfsHandler, file: u64, offset: u64, data: &[u8]) -> Result<usize, Errno> {
    handler.pwrite(file, offset, data).map_err(handler_error)
}

fn seek(handler: &mut RamfsHandler, file: u64, offset: i64, whence: u32) -> Result<u64, Errno> {
    handler.seek(file, offset, whence).map_err(handler_error)
}

#[test]
fn positional_io_does_not_move_the_cursor() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "a", flags(O_RDWR | O_CREAT)).expect("open");
    assert_eq!(
        pwrite(&mut handler, file, 0, b"abcdefghij").expect("pwrite"),
        10
    );
    assert_eq!(seek(&mut handler, file, 0, 1).expect("cursor"), 0);

    let mut data = [0u8; 3];
    assert_eq!(pread(&mut handler, file, 2, &mut data).expect("pread"), 3);
    assert_eq!(&data, b"cde");
    assert_eq!(
        seek(&mut handler, file, 0, 1).expect("cursor after pread"),
        0
    );

    // A sequential read moves the cursor; positional I/O around it does not.
    assert_eq!(seek(&mut handler, file, 4, 0).expect("seek set"), 4);
    assert_eq!(read(&mut handler, file, &mut data[..2]).expect("read"), 2);
    assert_eq!(&data[..2], b"ef");
    assert_eq!(
        seek(&mut handler, file, 0, 1).expect("cursor after read"),
        6
    );
    assert_eq!(pwrite(&mut handler, file, 8, b"XY").expect("pwrite"), 2);
    assert_eq!(
        seek(&mut handler, file, 0, 1).expect("cursor after pwrite"),
        6
    );
    assert_eq!(
        pread(&mut handler, file, 8, &mut data[..2]).expect("pread"),
        2
    );
    assert_eq!(&data[..2], b"XY");
}

#[test]
fn seek_set_cur_end_and_hole() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "b", flags(O_RDWR | O_CREAT)).expect("open");
    assert_eq!(write(&mut handler, file, b"abcdefghij").expect("write"), 10);
    assert_eq!(seek(&mut handler, file, 0, 0).expect("set"), 0);
    assert_eq!(seek(&mut handler, file, 4, 1).expect("cur"), 4);
    assert_eq!(seek(&mut handler, file, -2, 2).expect("end"), 8);
    assert_eq!(seek(&mut handler, file, 0, 2).expect("end"), 10);
    assert_eq!(seek(&mut handler, file, 100, 0).expect("past eof"), 100);
    let mut data = [0u8; 4];
    assert_eq!(
        read(&mut handler, file, &mut data).expect("past eof read"),
        0
    );

    assert_eq!(
        pwrite(&mut handler, file, 15, b"XY").expect("hole pwrite"),
        2
    );
    assert_eq!(handler.fstat(file).expect("stat").size, 17);
    let mut hole = [0xffu8; 7];
    assert_eq!(
        pread(&mut handler, file, 10, &mut hole).expect("hole pread"),
        7
    );
    assert_eq!(&hole, &[0, 0, 0, 0, 0, b'X', b'Y']);
    assert_eq!(seek(&mut handler, file, -2, 2).expect("end"), 15);
    assert_eq!(read(&mut handler, file, &mut data[..2]).expect("read"), 2);
    assert_eq!(&data[..2], b"XY");
}

#[test]
fn seek_rejects_negative_and_unknown_whence() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "c", flags(O_RDWR | O_CREAT)).expect("open");
    assert_eq!(seek(&mut handler, file, -1, 0), Err(Errno::EINVAL));
    assert_eq!(seek(&mut handler, file, 0, 9), Err(Errno::EINVAL));
}

#[test]
fn positional_io_respects_access_mode() {
    let mut handler = RamfsHandler::new(|| 1000);
    let reader = open(&mut handler, 10, "d", flags(O_RDONLY | O_CREAT)).expect("read open");
    assert_eq!(pwrite(&mut handler, reader, 0, b"x"), Err(Errno::EBADF));
    let writer = open(&mut handler, 11, "e", flags(O_WRONLY | O_CREAT)).expect("write open");
    let mut data = [0u8; 1];
    assert_eq!(pread(&mut handler, writer, 0, &mut data), Err(Errno::EBADF));
}

#[test]
fn hard_link_shares_data_and_link_count() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "src", flags(O_RDWR | O_CREAT)).expect("open");
    write(&mut handler, file, b"shared").expect("write");
    close(&mut handler, file).expect("close");
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Link {
            path: b"dst",
            target: b"src",
        },
    )
    .expect("link");
    let linked = open(&mut handler, 11, "dst", flags(O_RDONLY)).expect("open link");
    let mut data = [0u8; 6];
    assert_eq!(read(&mut handler, linked, &mut data).expect("read"), 6);
    assert_eq!(&data, b"shared");
    assert_eq!(handler.fstat(linked).expect("stat").nlink, 2);
    close(&mut handler, linked).expect("close");
    call_status(&mut handler, root, Call::Unlink { path: b"src" }).expect("unlink src");
    let linked = open(&mut handler, 12, "dst", flags(O_RDONLY)).expect("open remaining");
    assert_eq!(handler.fstat(linked).expect("stat").nlink, 1);
    close(&mut handler, linked).expect("close");
    handler.fs.audit().expect("audit");
}

#[test]
fn chown_variants_change_owner_and_clear_setid() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "owned", flags(O_RDWR | O_CREAT)).expect("open");
    close(&mut handler, file).expect("close");
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Chmod {
            mode: 0o6755,
            path: b"owned",
        },
    )
    .expect("chmod");
    call_status(
        &mut handler,
        root,
        Call::Chown {
            uid: 1000,
            gid: 100,
            path: b"owned",
        },
    )
    .expect("chown");
    let ino = handler.fs.lookup("owned").expect("lookup");
    let stat = handler.fs.stat(ino).expect("stat");
    assert_eq!((stat.uid, stat.gid), (1000, 100));
    assert_eq!(stat.mode & 0o7777, 0o755);

    call_status(
        &mut handler,
        root,
        Call::Symlink {
            path: b"link",
            target: b"owned",
        },
    )
    .expect("symlink");
    call_status(
        &mut handler,
        root,
        Call::Lchown {
            uid: 2000,
            gid: u32::MAX,
            path: b"link",
        },
    )
    .expect("lchown");
    let link_ino = handler.fs.lookup_no_follow("link").expect("link ino");
    assert_eq!(handler.fs.stat(link_ino).expect("link stat").uid, 2000);
    assert_eq!(handler.fs.stat(ino).expect("target stat").uid, 1000);

    let handle = open(&mut handler, 11, "owned", flags(O_RDONLY)).expect("open owned");
    call_status(
        &mut handler,
        handle,
        Call::Fchown {
            uid: u32::MAX,
            gid: 200,
        },
    )
    .expect("fchown");
    assert_eq!(handler.fstat(handle).expect("stat").gid, 200);
    close(&mut handler, handle).expect("close");
}

#[test]
fn mkfifo_and_mknod_report_special_types() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Mkfifo {
            mode: 0o640,
            path: b"pipe",
        },
    )
    .expect("mkfifo");
    call_status(
        &mut handler,
        root,
        Call::Mknod {
            mode: 0o020600,
            dev: 0x1234,
            path: b"null",
        },
    )
    .expect("mknod");
    let pipe = handler.fs.lookup("pipe").expect("pipe");
    assert_eq!(
        handler.fs.stat(pipe).expect("pipe stat").mode & S_IFMT,
        S_IFIFO
    );
    let device = handler.fs.lookup("null").expect("device");
    assert_eq!(
        handler.fs.stat(device).expect("device stat").mode & S_IFMT,
        S_IFCHR
    );
    let mut buffer = [0u8; 256];
    let read = handler
        .fs
        .readdir(root, 0, &mut buffer, 1000)
        .expect("readdir");
    assert!(
        DirEntryIter::new(&buffer[..read])
            .map(|entry| entry.expect("entry"))
            .any(|entry| entry.name == b"pipe" && entry.header.kind == DT_FIFO)
    );
}

#[test]
fn utimens_sets_and_omits_times() {
    let mut handler = RamfsHandler::new(|| 1000);
    let file = open(&mut handler, 10, "times", flags(O_RDWR | O_CREAT)).expect("open");
    close(&mut handler, file).expect("close");
    let root = root(&mut handler);
    call_status(
        &mut handler,
        root,
        Call::Utimens {
            path: b"times",
            atime: raven_proto_fs::SetTime::Set(111),
            mtime: raven_proto_fs::SetTime::Set(222),
            follow: true,
        },
    )
    .expect("utimens");
    let ino = handler.fs.lookup("times").expect("lookup");
    let stat = handler.fs.stat(ino).expect("stat");
    assert_eq!((stat.atime, stat.mtime), (111, 222));

    call_status(
        &mut handler,
        root,
        Call::Utimens {
            path: b"times",
            atime: raven_proto_fs::SetTime::Now,
            mtime: raven_proto_fs::SetTime::Omit,
            follow: true,
        },
    )
    .expect("utimens now");
    let stat = handler.fs.stat(ino).expect("stat");
    assert_eq!((stat.atime, stat.mtime), (1000, 222));
}

#[test]
fn a_multi_component_path_longer_than_the_old_field_is_carried() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    let a = [b'a'; 100];
    let b = [b'b'; 100];
    let c = [b'c'; 100];
    let mut path = Vec::new();
    path.extend_from_slice(&a);
    path.push(b'/');
    path.extend_from_slice(&b);
    path.push(b'/');
    path.extend_from_slice(&c);
    assert!(path.len() > 255);
    let mut parent = Vec::new();
    parent.extend_from_slice(&a);
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: &parent,
        },
    )
    .expect("mkdir a");
    parent.push(b'/');
    parent.extend_from_slice(&b);
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: &parent,
        },
    )
    .expect("mkdir a/b");
    call_status(
        &mut handler,
        root,
        Call::Mkdir {
            mode: 0o755,
            path: &path,
        },
    )
    .expect("mkdir");
    let (op, response) = call(&mut handler, root, Call::Lstat { path: &path }).expect("lstat");
    match CallResponse::decode(op, &response).expect("decode") {
        CallResponse::Stat { status: 0, stat } => assert_eq!(stat.mode & S_IFMT, S_IFDIR),
        other => panic!("unexpected response: {other:?}"),
    }
}

#[test]
fn statvfs_reports_capacity_and_fragment_size() {
    let mut handler = RamfsHandler::new(|| 1000);
    let root = root(&mut handler);
    let (op, response) = call(&mut handler, root, Call::Statvfs).expect("statvfs");
    match CallResponse::decode(op, &response).expect("decode") {
        CallResponse::StatVfs { status: 0, statvfs } => {
            assert_eq!(statvfs.block_size, 4096);
            assert_eq!(statvfs.fragment_size, 4096);
            assert!(statvfs.blocks > 0);
            assert!(statvfs.free_blocks <= statvfs.blocks);
            assert_eq!(statvfs.name_max, 255);
        }
        other => panic!("unexpected response: {other:?}"),
    }
}

struct TestFifo {
    next: u32,
    readers: BTreeMap<u32, bool>,
}

impl TestFifo {
    fn new() -> Self {
        Self {
            next: 1,
            readers: BTreeMap::new(),
        }
    }
}

impl FifoBackend for TestFifo {
    fn pipe(&mut self) -> Result<(Handle, Handle), Errno> {
        let read = Handle(self.next);
        let write = Handle(self.next + 1);
        self.next += 2;
        self.readers.insert(write.0, true);
        Ok((read, write))
    }

    fn dup(&mut self, _handle: Handle, _rights: Rights) -> Result<Handle, Errno> {
        let duplicate = Handle(self.next);
        self.next += 1;
        Ok(duplicate)
    }

    fn close(&mut self, handle: Handle) {
        self.readers.remove(&handle.0);
    }

    fn readers_present(&mut self, write: Handle) -> Result<bool, Errno> {
        self.readers.get(&write.0).copied().ok_or(Errno::EBADF)
    }
}

#[test]
fn fifo_open_attaches_a_pipe_and_enxio_without_a_reader() {
    let mut handler = RamfsHandler::with_backend(|| 1000, false, 0o755, TestFifo::new());
    handler.expect_open(1, "");
    let root = match handler.open_with("", flags(O_RDONLY), 0, &ctx()) {
        Ok(Opened::File(id)) => id,
        other => panic!("root open: {other:?}"),
    };
    let request = CallRequest::new(Call::Mkfifo {
        mode: 0o640,
        path: b"pipe",
    });
    let mut encoded = [0u8; 640];
    let length = request.encode(&mut encoded).expect("encode mkfifo");
    let mut response = [0u8; 640];
    handler
        .call(root, &encoded[..length], &mut response)
        .expect("mkfifo");

    handler.expect_open(2, "pipe");
    let read = OpenFlags::from_linux(O_RDONLY | O_NONBLOCK).expect("read flags");
    match handler.open_with("pipe", read, 0, &ctx()) {
        Ok(Opened::Attach(handle)) => assert_eq!(handle, Handle(3)),
        other => panic!("fifo read open: {other:?}"),
    }

    handler.fifos.backend_mut().readers.insert(2, false);
    handler.expect_open(3, "pipe");
    let write = OpenFlags::from_linux(O_WRONLY | O_NONBLOCK).expect("write flags");
    assert_eq!(
        handler.open_with("pipe", write, 0, &ctx()),
        Err(HandlerError::Errno(Errno::ENXIO))
    );
    // Reopen after HUP and keep the new reader live across both unlinks.
    handler.expect_open(4, "pipe");
    assert!(matches!(
        handler.open_with("pipe", read, 0, &ctx()),
        Ok(Opened::Attach(_))
    ));
    let request = CallRequest::new(Call::Link {
        path: b"alias",
        target: b"pipe",
    });
    let length = request.encode(&mut encoded).unwrap();
    handler
        .call(root, &encoded[..length], &mut response)
        .unwrap();
    let request = CallRequest::new(Call::Unlink { path: b"pipe" });
    let length = request.encode(&mut encoded).unwrap();
    handler
        .call(root, &encoded[..length], &mut response)
        .unwrap();
    assert_eq!(handler.fifos.backend_mut().readers.len(), 1);
    let request = CallRequest::new(Call::Unlink { path: b"alias" });
    let length = request.encode(&mut encoded).unwrap();
    handler
        .call(root, &encoded[..length], &mut response)
        .unwrap();
    assert!(
        handler.fifos.backend_mut().readers.is_empty(),
        "write template survived unlink"
    );
}

fn fake_mint(cookie: u64, _flags: u32) -> Result<Handle, Errno> {
    Ok(Handle(100 + u32::try_from(cookie).unwrap_or(0)))
}

fn node<B: FifoBackend>(
    handler: &mut RamfsHandler<B>,
    request: FsNode<'_>,
) -> Result<(FsNodeReply, Vec<u8>, Option<Handle>), Errno> {
    let mut encoded = [0u8; 256];
    let length = request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
    let mut response = [0u8; 512];
    let out = handler
        .fsnode_out(&encoded[..length], &mut response, &ctx())
        .map_err(handler_error)?;
    let reply = FsNodeReply::decode(&response[..36]).map_err(|_| Errno::EPROTO)?;
    let link_len = usize::try_from(reply.length).unwrap_or(0);
    let link = response[36..36 + link_len].to_vec();
    Ok((reply, link, out.attach))
}

#[test]
fn path_final_rename_releases_replaced_fifo_and_unlink_releases_source() {
    let mut handler = RamfsHandler::with_backend(|| 1, false, 0o755, TestFifo::new());
    let mut create = |path| {
        let ino = handler
            .fs
            .mkfifo_at_owned(ROOT_INO, path, 0o600, 0, 0, 1)
            .unwrap();
        handler.fifos.open(ino, true, false, false).unwrap();
        ino
    };
    let src = create("src");
    let dest = create("dest");
    node(
        &mut handler,
        FsNode::PathFinal {
            parent: ROOT_INO,
            expected: src,
            second: dest,
            second_parent: ROOT_INO,
            root: 0,
            name: b"src",
            second_name: b"dest",
            request: &encode_call(Call::Rename {
                from: b"src",
                to: b"dest",
            }),
        },
    )
    .unwrap();
    assert!(handler.fs.stat(dest).is_err());
    assert_eq!(handler.fifos.backend_mut().readers.len(), 1);
    node(
        &mut handler,
        FsNode::PathFinal {
            parent: ROOT_INO,
            expected: src,
            second: EXPECT_MISSING,
            second_parent: 0,
            root: 0,
            name: b"dest",
            second_name: b"",
            request: &encode_call(Call::Unlink { path: b"dest" }),
        },
    )
    .unwrap();
    assert!(handler.fs.stat(src).is_err());
    assert!(handler.fifos.backend_mut().readers.is_empty());
}

#[test]
fn failed_mint_releases_new_inode_and_reference() {
    let mut handler = RamfsHandler::with_root_mode(|| 1, 0o755);
    handler.mint = |_, _| Err(Errno::EMFILE);
    let before = handler.fs.statfs();
    assert_eq!(
        node(
            &mut handler,
            FsNode::OpenFinal {
                parent: ROOT_INO,
                expected: EXPECT_MISSING,
                wire_flags: flags(O_CREAT | O_RDWR).to_wire(),
                mode: 0o644,
                requires_dir: false,
                name: b"temp",
            }
        )
        .unwrap_err(),
        Errno::EMFILE
    );
    assert!(handler.refs.is_empty());
    assert_eq!(handler.opens.len(), 0);
    assert_eq!(handler.fs.statfs(), before);
}

#[test]
fn fsnode_walks_root_child_parent_and_opens_the_final_ofd() {
    let mut handler = RamfsHandler::new(|| 1);
    handler.mint = fake_mint;
    let file = open(&mut handler, 1, "/f", flags(O_CREAT | O_RDWR)).unwrap();
    write(&mut handler, file, b"hello").unwrap();

    let (root, _, attach) = node(&mut handler, FsNode::Root { flags: 0 }).unwrap();
    assert_eq!(root.kind, u16::from(DT_DIR));
    assert_eq!(root.reference, ROOT_INO);
    assert!(attach.is_none());

    let (child, _, _) = node(
        &mut handler,
        FsNode::Child {
            dir_ref: ROOT_INO,
            need_link: false,
            name: b"f",
        },
    )
    .unwrap();
    assert_eq!(child.kind, u16::from(DT_REG));
    let (parent, _, _) = node(
        &mut handler,
        FsNode::Parent {
            dir_ref: child.reference,
        },
    )
    .unwrap();
    assert_eq!(parent.reference, ROOT_INO);

    let (reply, link, attach) = node(
        &mut handler,
        FsNode::OpenFinal {
            parent: ROOT_INO,
            expected: child.reference,
            wire_flags: OpenFlags::READ.to_wire(),
            mode: 0,
            requires_dir: false,
            name: b"f",
        },
    )
    .unwrap();
    assert_eq!(reply.kind, u16::from(DT_REG));
    assert_eq!(reply.flags & FSNODE_FLAG_OFD, FSNODE_FLAG_OFD);
    assert!(link.is_empty());
    let attach = attach.expect("ofd attachment");
    let cookie = u64::from(attach.0 - 100);
    let mut buffer = [0u8; 5];
    assert_eq!(handler.pread(cookie, 0, &mut buffer).unwrap(), 5);
    assert_eq!(&buffer, b"hello");

    assert_eq!(
        node(
            &mut handler,
            FsNode::OpenFinal {
                parent: ROOT_INO,
                expected: child.reference ^ 1,
                wire_flags: OpenFlags::READ.to_wire(),
                mode: 0,
                requires_dir: false,
                name: b"f",
            },
        )
        .unwrap_err(),
        Errno::ESTALE
    );
    assert_eq!(
        node(
            &mut handler,
            FsNode::OpenFinal {
                parent: ROOT_INO,
                expected: child.reference,
                wire_flags: OpenFlags::from_linux(O_CREAT | O_EXCL | O_RDWR)
                    .unwrap()
                    .to_wire(),
                mode: 0o644,
                requires_dir: false,
                name: b"f",
            },
        )
        .unwrap_err(),
        Errno::EEXIST
    );
}

#[test]
fn fsnode_child_returns_link_bytes_and_open_final_create_attaches() {
    let mut handler = RamfsHandler::new(|| 1);
    handler.mint = fake_mint;
    handler.fs.symlink_at(ROOT_INO, "/l", b"target", 1).unwrap();

    let (link, bytes, _) = node(
        &mut handler,
        FsNode::Child {
            dir_ref: ROOT_INO,
            need_link: true,
            name: b"l",
        },
    )
    .unwrap();
    assert_eq!(link.kind, u16::from(DT_LNK));
    assert_eq!(link.flags & FSNODE_FLAG_LINK, FSNODE_FLAG_LINK);
    assert_eq!(bytes, b"target");

    let (created, _, attach) = node(
        &mut handler,
        FsNode::OpenFinal {
            parent: ROOT_INO,
            expected: EXPECT_MISSING,
            wire_flags: OpenFlags::from_linux(O_CREAT | O_RDWR).unwrap().to_wire(),
            mode: 0o644,
            requires_dir: false,
            name: b"new",
        },
    )
    .unwrap();
    assert_eq!(created.kind, u16::from(DT_REG));
    let attach = attach.expect("created OFD");
    assert!(attach.0 >= 100);
    let cookie = u64::from(attach.0 - 100);
    assert_eq!(handler.fstat(cookie).unwrap().size, 0);
    let dir = open(&mut handler, 90, "", flags(O_RDONLY)).unwrap();
    call_status(&mut handler, dir, Call::Unlink { path: b"new" }).unwrap();
    assert_eq!(handler.fstat(cookie).unwrap().nlink, 0);
    close(&mut handler, cookie).unwrap();
    assert!(handler.fs.stat(created.reference).is_err());

    assert_eq!(
        node(
            &mut handler,
            FsNode::OpenFinal {
                parent: ROOT_INO,
                expected: link.reference,
                wire_flags: OpenFlags::from_linux(O_NOFOLLOW | O_RDONLY)
                    .unwrap()
                    .to_wire(),
                mode: 0,
                requires_dir: false,
                name: b"l",
            },
        )
        .unwrap_err(),
        Errno::ELOOP
    );
}
