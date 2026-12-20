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

    fn pids(&self) -> Result<Vec<u32>, Errno> {
        Ok(self.pids.keys().copied().collect())
    }

    fn process_stats(&self, pid: u32) -> Result<raven_abi::observe::ProcessStats, Errno> {
        if pid != 8193 {
            return Err(Errno::ENOSYS);
        }
        Ok(raven_abi::observe::ProcessStats {
            state: u64::from(b'S'),
            threads: 2,
            user_ns: 240_000_000,
            system_ns: 60_000_000,
            start_ns: 1_240_000_000,
            resident_bytes: 4096 * 3,
            virtual_bytes: 4096 * 9,
            minor_faults: 17,
            major_faults: 3,
            ..Default::default()
        })
    }

    fn system_stats(&self) -> Result<raven_abi::observe::SystemStats, Errno> {
        Ok(raven_abi::observe::SystemStats {
            uptime_ns: 127_500_000_000,
            boot_time_ns: 1_700_000_000_000_000_000,
            total_memory_bytes: 4096 * 1024,
            free_memory_bytes: 4096 * 512,
            load_hundredths: [125, 64, 5],
            runnable_threads: 2,
            live_threads: 7,
            last_pid: 8193,
        })
    }

    fn cpu_stats(&self) -> Result<Vec<raven_abi::observe::CpuStats>, Errno> {
        Ok(vec![
            raven_abi::observe::CpuStats {
                index: 0,
                user_ns: 15_110_000_000,
                system_ns: 2_500_000_000,
                idle_ns: 100_000_000_000,
            },
            raven_abi::observe::CpuStats {
                index: 2,
                user_ns: 25_060_000_000,
                system_ns: 1_020_000_000,
                idle_ns: 90_400_000_000,
            },
        ])
    }

    fn io_stats(&self, pid: u32) -> Result<raven_abi::observe::IoStats, Errno> {
        if !self.pids.contains_key(&pid) {
            return Err(Errno::ESRCH);
        }
        Ok(raven_abi::observe::IoStats {
            read_bytes: 4096,
            write_bytes: 32,
            read_calls: 2,
            write_calls: 1,
            net_rx_bytes: 19,
            net_tx_bytes: 11,
        })
    }

    fn interfaces(&self) -> Result<Vec<model::InterfaceStats>, Errno> {
        Ok(vec![model::InterfaceStats {
            name: "eth0".into(),
            rx_bytes: 4096,
            rx_packets: 13,
            rx_errors: 1,
            rx_drops: 2,
            tx_bytes: 2048,
            tx_packets: 8,
            tx_errors: 0,
            tx_drops: 3,
        }])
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
        vec![
            b"self".to_vec(),
            b"meminfo".to_vec(),
            b"stat".to_vec(),
            b"uptime".to_vec(),
            b"loadavg".to_vec(),
            b"processes".to_vec(),
            b"snapshot-v1".to_vec(),
            b"net".to_vec(),
            b"1".to_vec(),
            b"42".to_vec()
        ]
    );
}

#[test]
fn snapshot_streams_the_same_six_files_and_is_stable_across_reads() {
    let mut server = ProcFs::new(FakeKernel::new(8193, &[(8193, b"worker ) x")]));
    let batch = server
        .open("/snapshot-v1", OpenFlags::READ, Handle(9))
        .unwrap();
    let mut expected = Vec::new();
    for path in [
        "/stat",
        "/meminfo",
        "/loadavg",
        "/uptime",
        "/net/dev",
        "/processes",
    ] {
        let file = server.open(path, OpenFlags::READ, Handle(9)).unwrap();
        expected.extend(read_all(&mut server, file));
        server.close(file).unwrap();
        if path != "/processes" {
            expected.push(0);
        }
    }
    let mut first = [0; 7];
    assert_eq!(server.read(batch, &mut first), Ok(7));
    server.kernel.pids.clear();
    let mut got = first.to_vec();
    got.extend(read_all(&mut server, batch));
    assert_eq!(got, expected);
    let fresh = server
        .open("/snapshot-v1", OpenFlags::READ, Handle(9))
        .unwrap();
    assert!(read_all(&mut server, fresh).ends_with(&[0]));
}

#[test]
fn batched_process_file_streams_stat_and_io_together() {
    let mut server = ProcFs::new(FakeKernel::new(8193, &[(8193, b"worker ) x")]));
    let stat = server
        .open("/8193/stat", OpenFlags::READ, Handle(9))
        .unwrap();
    let stat = read_all(&mut server, stat);
    let batch = server
        .open("/processes", OpenFlags::READ, Handle(9))
        .unwrap();
    assert_eq!(server.fstat(batch).unwrap().mode, S_IFREG | 0o444);
    let mut expected = stat.strip_suffix(b"\n").unwrap().to_vec();
    expected.extend_from_slice(b"\t4096 32 19 11\n");
    assert_eq!(read_all(&mut server, batch), expected);
}

#[test]
fn net_directory_exposes_interface_bytes_separately_from_process_payload() {
    let mut server = server(42);
    let net = server.open("/net", OpenFlags::READ, Handle(9)).unwrap();
    assert_eq!(names(&read_all(&mut server, net)), vec![b"dev".to_vec()]);
    let file = server.open("/net/dev", OpenFlags::READ, Handle(9)).unwrap();
    let bytes = read_all(&mut server, file);
    let text = core::str::from_utf8(&bytes).unwrap();
    let fields: Vec<_> = text.lines().last().unwrap().split_whitespace().collect();
    assert_eq!(fields[..6], ["eth0:", "4096", "13", "1", "2", "0"]);
    assert_eq!(fields[9..13], ["2048", "8", "0", "3"]);
}

#[test]
fn cpu_idle_uptime_and_load_are_rendered_in_their_own_units() {
    let mut server = server(42);
    for (path, expected) in [
        (
            "/stat",
            "cpu  4017 0 352 19040 0 0 0 0 0 0\ncpu0 1511 0 250 10000 0 0 0 0 0 0\ncpu2 2506 0 102 9040 0 0 0 0 0 0\nbtime 1700000000\nprocs_running 2\n",
        ),
        ("/uptime", "127.50 190.40\n"),
        ("/loadavg", "1.25 0.64 0.05 2/7 8193\n"),
    ] {
        let file = server.open(path, OpenFlags::READ, Handle(9)).unwrap();
        assert_eq!(read_all(&mut server, file), expected.as_bytes());
    }
}

#[test]
fn meminfo_is_listed_as_a_read_only_file_and_uses_measured_values() {
    let mut server = server(42);
    let file = server.open("/meminfo", OpenFlags::READ, Handle(9)).unwrap();
    assert_eq!(server.fstat(file).unwrap().mode, S_IFREG | 0o444);
    assert_eq!(
        read_all(&mut server, file),
        b"MemTotal:           4096 kB\nMemFree:            2048 kB\n"
    );
}

#[test]
fn lists_high_pids_and_exposes_linux_stat_positions() {
    let mut server = ProcFs::new(FakeKernel::new(8193, &[(8193, b"worker")]));
    let root = server.open("/", OpenFlags::READ, Handle(1)).unwrap();
    assert!(names(&read_all(&mut server, root)).contains(&b"8193".to_vec()));

    let stat = server
        .open("/self/stat", OpenFlags::READ, Handle(1))
        .unwrap();
    let bytes = read_all(&mut server, stat);
    let fields: Vec<_> = core::str::from_utf8(&bytes)
        .unwrap()
        .split_whitespace()
        .collect();
    assert_eq!(fields[0..4], ["8193", "(worker)", "S", "1"]);
    assert_eq!(fields[9], "17");
    assert_eq!(fields[11], "3");
    assert_eq!(fields[13..15], ["24", "6"]);
    assert_eq!(fields[19], "2");
    assert_eq!(fields[21..24], ["124", "36864", "3"]);

    let status = server
        .open("/8193/status", OpenFlags::READ, Handle(1))
        .unwrap();
    let bytes = read_all(&mut server, status);
    let text = core::str::from_utf8(&bytes).unwrap();
    assert!(text.contains("VmSize:\t36 kB\n"));
    assert!(text.contains("VmRSS:\t12 kB\n"));
    assert!(text.contains("Threads:\t2\n"));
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
    assert_eq!(
        names(&packed),
        vec![b"stat".to_vec(), b"status".to_vec(), b"io".to_vec()]
    );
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
        vec![b"stat".to_vec(), b"status".to_vec(), b"io".to_vec()]
    );
}

#[test]
fn io_uses_the_callers_pid_and_keeps_network_and_logical_io_distinct() {
    let mut server = server(42);
    let file = server.open("/self/io", OpenFlags::READ, Handle(9)).unwrap();
    assert_eq!(
        read_all(&mut server, file),
        b"rchar: 4096\nwchar: 32\nsyscr: 2\nsyscw: 1\nnet_rx_bytes: 19\nnet_tx_bytes: 11\n"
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
    for path in ["/loadavg/extra", "/uptime/extra", "/0", "/007", "/42/maps"] {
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
    assert_eq!(
        stat.size, 0,
        "synthetic stat files have no persistent length"
    );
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
            assert_eq!(stat.size, 0);
        }
        other => panic!("unexpected reply {other:?}"),
    }
}

#[test]
fn lstat_of_an_absent_path_returns_a_negative_errno() {
    let mut server = server(42);
    let root = server.open("/", OpenFlags::READ, Handle(1)).expect("root");
    let request = CallRequest::new(Call::Lstat { path: b"unknown" });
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
