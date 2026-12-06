// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the procfs server state.

use super::*;
use alloc::collections::BTreeMap;
use alloc::vec;

struct FakeKernel {
    self_pid: u32,
    pids: BTreeMap<u32, PidInfo>,
}

impl FakeKernel {
    fn new(self_pid: u32, pids: &[(u32, &[u8])]) -> Self {
        let mut map = BTreeMap::new();
        for (pid, command) in pids {
            map.insert(*pid, info(*pid, command));
        }
        Self {
            self_pid,
            pids: map,
        }
    }
}

impl Kernel for FakeKernel {
    fn request_pid(&self, _request: Handle) -> Result<u32, Errno> {
        Ok(self.self_pid)
    }

    fn pid_info(&self, pid: u32) -> Result<PidInfo, Errno> {
        self.pids.get(&pid).copied().ok_or(Errno::ESRCH)
    }
}

fn info(pid: u32, command: &[u8]) -> PidInfo {
    let mut words = [0u64; model::PID_INFO_WORDS];
    words[0] = u64::from(pid);
    words[1] = 1;
    words[2] = u64::from(pid);
    words[3] = u64::from(pid);
    for (index, chunk) in command.chunks(8).enumerate() {
        let mut bytes = [0u8; 8];
        bytes[..chunk.len()].copy_from_slice(chunk);
        words[8 + index] = u64::from_le_bytes(bytes);
    }
    PidInfo::decode(&words)
}

fn server(self_pid: u32) -> ProcFs<FakeKernel> {
    ProcFs::new(FakeKernel::new(self_pid, &[(1, b"init"), (42, b"brush")]))
}

fn read_all(server: &mut ProcFs<FakeKernel>, file: u64) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 64];
    loop {
        let length = server.read(file, &mut buffer).expect("read");
        if length == 0 {
            return out;
        }
        out.extend_from_slice(&buffer[..length]);
    }
}

fn names(packed: &[u8]) -> Vec<Vec<u8>> {
    raven_proto_fs::DirEntryIter::new(packed)
        .map(|entry| entry.expect("valid entry").name.to_vec())
        .collect()
}

#[test]
fn root_lists_self_then_live_pids() {
    let mut server = server(7);
    let file = server.open("/", OpenFlags::READ, Handle(1)).expect("open");
    let packed = read_all(&mut server, file);
    assert_eq!(
        names(&packed),
        vec![b"self".to_vec(), b"1".to_vec(), b"42".to_vec()]
    );
}

#[test]
fn the_empty_path_and_slash_name_the_root() {
    let mut server = server(7);
    assert!(server.open("", OpenFlags::READ, Handle(1)).is_ok());
    assert!(server.open("/", OpenFlags::READ, Handle(1)).is_ok());
}

#[test]
fn pid_directory_lists_stat_and_status() {
    let mut server = server(7);
    let file = server
        .open("/42", OpenFlags::READ, Handle(1))
        .expect("open");
    let packed = read_all(&mut server, file);
    assert_eq!(names(&packed), vec![b"stat".to_vec(), b"status".to_vec()]);
}

#[test]
fn stat_and_status_come_from_the_kernel_snapshot() {
    let mut server = server(7);
    let stat = server
        .open("/42/stat", OpenFlags::READ, Handle(1))
        .expect("open");
    assert_eq!(read_all(&mut server, stat), b"42 (brush)\n".to_vec());
    let status = server
        .open("/42/status", OpenFlags::READ, Handle(1))
        .expect("open");
    assert_eq!(
        read_all(&mut server, status),
        b"Name:\tbrush\nTgid:\t42\nPid:\t42\nPPid:\t1\nUid:\t0\t0\nGid:\t0\t0\n".to_vec()
    );
}

#[test]
fn self_resolves_to_the_request_client_pid() {
    let mut server = server(42);
    let file = server
        .open("/self/stat", OpenFlags::READ, Handle(9))
        .expect("open");
    assert_eq!(read_all(&mut server, file), b"42 (brush)\n".to_vec());
    let dir = server
        .open("/self", OpenFlags::READ, Handle(9))
        .expect("open");
    assert_eq!(
        names(&read_all(&mut server, dir)),
        vec![b"stat".to_vec(), b"status".to_vec()]
    );
}

#[test]
fn an_exited_pid_is_absent() {
    let mut server = server(7);
    assert_eq!(
        server.open("/99/stat", OpenFlags::READ, Handle(1)),
        Err(Errno::ENOENT)
    );
}

#[test]
fn paths_outside_the_contract_are_absent() {
    let mut server = server(7);
    for path in ["/loadavg", "/uptime", "/0", "/007", "/42/maps"] {
        assert_eq!(
            server.open(path, OpenFlags::READ, Handle(1)),
            Err(Errno::ENOENT),
            "{path}"
        );
    }
}

#[test]
fn a_write_open_is_refused_as_read_only() {
    let mut server = server(7);
    assert_eq!(
        server.open("/42/stat", OpenFlags::WRITE, Handle(1)),
        Err(Errno::EROFS)
    );
    assert_eq!(
        server.open("/42/stat", OpenFlags::READ_WRITE, Handle(1)),
        Err(Errno::EROFS)
    );
}

#[test]
fn fstat_reports_directory_and_read_only_file_modes() {
    let mut server = server(7);
    let root = server.open("/", OpenFlags::READ, Handle(1)).expect("root");
    assert_eq!(server.fstat(root).expect("fstat").mode & 0o7777, 0o555);
    assert_eq!(server.fstat(root).expect("fstat").mode & S_IFDIR, S_IFDIR);

    let dir = server.open("/42", OpenFlags::READ, Handle(1)).expect("dir");
    assert_eq!(server.fstat(dir).expect("fstat").mode & 0o7777, 0o555);

    let file = server
        .open("/42/stat", OpenFlags::READ, Handle(1))
        .expect("file");
    let stat = server.fstat(file).expect("fstat");
    assert_eq!(stat.mode & 0o7777, 0o444);
    assert_eq!(stat.mode & S_IFREG, S_IFREG);
    assert_eq!(stat.size, b"42 (brush)\n".len() as u64);
}

#[test]
fn lstat_answers_the_vfs_walk() {
    let mut server = server(42);
    let root = server.open("/", OpenFlags::READ, Handle(1)).expect("root");
    let request = CallRequest::new(Call::Lstat { path: b"self" });
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 128];
    let written = server
        .call(root, &encoded[..length], &mut response, Handle(9))
        .expect("call");
    let reply = CallResponse::decode(request.op(), &response[..written]).expect("decode");
    match reply {
        CallResponse::Stat { status: 0, stat } => {
            assert_eq!(stat.mode & S_IFDIR, S_IFDIR);
            assert_eq!(stat.ino, 42);
        }
        other => panic!("unexpected reply {other:?}"),
    }
}

#[test]
fn lstat_of_the_stat_file_is_a_regular_file() {
    let mut server = server(42);
    let root = server.open("/", OpenFlags::READ, Handle(1)).expect("root");
    let request = CallRequest::new(Call::Lstat { path: b"42/status" });
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 128];
    let written = server
        .call(root, &encoded[..length], &mut response, Handle(9))
        .expect("call");
    let reply = CallResponse::decode(request.op(), &response[..written]).expect("decode");
    match reply {
        CallResponse::Stat { status: 0, stat } => {
            assert_eq!(stat.mode & S_IFREG, S_IFREG);
            assert_eq!(
                stat.size,
                b"Name:\tbrush\nTgid:\t42\nPid:\t42\nPPid:\t1\nUid:\t0\t0\nGid:\t0\t0\n".len()
                    as u64
            );
        }
        other => panic!("unexpected reply {other:?}"),
    }
}

#[test]
fn lstat_of_an_absent_path_returns_a_negative_errno() {
    let mut server = server(42);
    let root = server.open("/", OpenFlags::READ, Handle(1)).expect("root");
    let request = CallRequest::new(Call::Lstat { path: b"loadavg" });
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 128];
    let written = server
        .call(root, &encoded[..length], &mut response, Handle(9))
        .expect("call");
    let reply = CallResponse::decode(request.op(), &response[..written]).expect("decode");
    assert_eq!(reply.status(), -(Errno::ENOENT.0 as i32));
}

#[test]
fn only_lstat_is_accepted_on_the_read_only_mount() {
    let mut server = server(42);
    let root = server.open("/", OpenFlags::READ, Handle(1)).expect("root");
    let request = CallRequest::new(Call::Sync);
    let mut encoded = [0u8; 64];
    let length = request.encode(&mut encoded).expect("encode");
    let mut response = [0u8; 64];
    let written = server
        .call(root, &encoded[..length], &mut response, Handle(9))
        .expect("call");
    let reply = CallResponse::decode(request.op(), &response[..written]).expect("decode");
    assert_eq!(reply.status(), -(Errno::EROFS.0 as i32));
}

#[test]
fn close_releases_the_open_object() {
    let mut server = server(7);
    let file = server
        .open("/42/stat", OpenFlags::READ, Handle(1))
        .expect("open");
    server.close(file).expect("close");
    assert_eq!(server.close(file), Err(Errno::EBADF));
    assert_eq!(server.fstat(file), Err(Errno::EBADF));
}

#[test]
fn a_short_buffer_streams_the_record_without_loss() {
    let mut server = server(7);
    let file = server
        .open("/42/stat", OpenFlags::READ, Handle(1))
        .expect("open");
    let mut buffer = [0u8; 4];
    let first = server.read(file, &mut buffer).expect("read");
    assert_eq!(&buffer[..first], b"42 (");
    let mut rest = Vec::new();
    loop {
        let length = server.read(file, &mut buffer).expect("read");
        if length == 0 {
            break;
        }
        rest.extend_from_slice(&buffer[..length]);
    }
    assert_eq!(rest, b"brush)\n".to_vec());
}

#[test]
fn reading_an_unknown_file_is_ebadf() {
    let mut server = server(7);
    let mut buffer = [0u8; 8];
    assert_eq!(server.read(999, &mut buffer), Err(Errno::EBADF));
}

#[test]
fn pread_does_not_move_the_cursor() {
    let mut server = server(7);
    let file = server
        .open("/42/stat", OpenFlags::READ, Handle(1))
        .expect("open");
    let mut buffer = [0u8; 5];
    let length = server.pread(file, 4, &mut buffer).expect("pread");
    assert_eq!(&buffer[..length], b"brush");
    let length = server.read(file, &mut buffer[..2]).expect("read");
    assert_eq!(&buffer[..length], b"42");
}

#[test]
fn seek_positions_the_cursor() {
    let mut server = server(7);
    let file = server
        .open("/42/status", OpenFlags::READ, Handle(1))
        .expect("open");
    assert_eq!(server.seek(file, 6, 0).expect("seek"), 6);
    let mut buffer = [0u8; 5];
    let length = server.read(file, &mut buffer).expect("read");
    assert_eq!(&buffer[..length], b"brush");
    let end = server.seek(file, 0, 2).expect("seek end");
    assert_eq!(
        end,
        b"Name:\tbrush\nTgid:\t42\nPid:\t42\nPPid:\t1\nUid:\t0\t0\nGid:\t0\t0\n".len() as u64
    );
    let length = server.read(file, &mut buffer).expect("read");
    assert_eq!(length, 0);
    assert_eq!(server.seek(file, 0, 7), Err(Errno::EINVAL));
    assert_eq!(server.seek(999, 0, 0), Err(Errno::EBADF));
}
