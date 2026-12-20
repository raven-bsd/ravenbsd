// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the procfs record model.

use super::*;
use alloc::vec;
use raven_proto_fs::DirEntryIter;

fn words(identity: [u64; 8], command: &[u8]) -> [u64; PID_INFO_WORDS] {
    let mut out = [0u64; PID_INFO_WORDS];
    out[..8].copy_from_slice(&identity);
    for (index, chunk) in command.chunks(8).enumerate() {
        let mut bytes = [0u8; 8];
        bytes[..chunk.len()].copy_from_slice(chunk);
        out[8 + index] = u64::from_le_bytes(bytes);
    }
    out
}

fn identity(pid: u64) -> PidInfo {
    PidInfo::decode(&words([pid, 1, pid, pid, 0, 0, 0, 0], b"brush"))
}

#[test]
fn parses_the_contracted_surface() {
    assert_eq!(parse(""), Some(Request::Root));
    assert_eq!(parse("/"), Some(Request::Root));
    assert_eq!(parse("self"), Some(Request::SelfDir));
    assert_eq!(parse("/self"), Some(Request::SelfDir));
    assert_eq!(parse("/self/stat"), Some(Request::SelfFile(Kind::Stat)));
    assert_eq!(parse("/self/status"), Some(Request::SelfFile(Kind::Status)));
    assert_eq!(parse("/1"), Some(Request::PidDir(1)));
    assert_eq!(parse("/42/stat"), Some(Request::PidFile(42, Kind::Stat)));
    assert_eq!(
        parse("/42/status"),
        Some(Request::PidFile(42, Kind::Status))
    );
    assert_eq!(parse("/42/"), Some(Request::PidDir(42)));
    assert_eq!(parse("/42/stat/"), Some(Request::PidFile(42, Kind::Stat)));
}

#[test]
fn rejects_everything_outside_the_surface() {
    assert_eq!(
        parse("/0"),
        None,
        "pid 0 is the kernel wildcard, not a directory"
    );
    assert_eq!(
        parse("/007"),
        None,
        "a non-canonical pid is not a pid directory"
    );
    assert_eq!(parse("/-1"), None);
    assert_eq!(parse("/loadavg/extra"), None);
    assert_eq!(parse("/uptime/extra"), None);
    assert_eq!(parse("/1/stat/extra"), None);
    assert_eq!(parse("/1/unknown"), None);
    assert_eq!(parse("/self/1"), None);
    assert_eq!(parse("/self/self"), None);
    assert_eq!(parse("/x"), None);
}

#[test]
fn decodes_the_kernel_identity_and_command() {
    let info = identity(42);
    assert_eq!(info.pid, 42);
    assert_eq!(info.ppid, 1);
    assert_eq!(info.pgid, 42);
    assert_eq!(info.sid, 42);
    assert_eq!(info.uid, 0);
    assert_eq!(info.euid, 0);
    assert_eq!(info.gid, 0);
    assert_eq!(info.egid, 0);
    assert_eq!(info.comm(), b"brush");
}

#[test]
fn a_command_without_a_nul_stops_at_the_window() {
    let long = [b'x'; COMMAND_BYTES];
    let info = PidInfo::decode(&words([7, 0, 7, 7, 0, 0, 0, 0], &long));
    assert_eq!(info.comm().len(), COMM_LEN);
    assert_eq!(info.comm(), &long[..COMM_LEN]);
}

#[test]
fn a_command_path_is_rendered_as_the_executable_basename() {
    // Linux `task->comm` and BSD `p_comm` carry the executable's last path component, while the
    // kernel record carries `argv[0]`; procps prints the stat comm, so a path must not leak.
    let info = PidInfo::decode(&words(
        [28, 1, 28, 28, 0, 0, 0, 0],
        b"/opt/k600/bin/procps-ng/ps",
    ));
    assert_eq!(info.comm(), b"ps");
    assert_eq!(info.stat_text(), b"28 (ps)\n".to_vec());
}

#[test]
fn a_long_basename_is_capped_at_the_linux_comm_width() {
    let info = PidInfo::decode(&words(
        [7, 0, 7, 7, 0, 0, 0, 0],
        b"/usr/bin/an-extremely-long-command-name",
    ));
    assert_eq!(info.comm(), b"an-extremely-lo");
}

#[test]
fn an_empty_command_is_an_empty_comm() {
    let info = PidInfo::decode(&words([7, 0, 7, 7, 0, 0, 0, 0], b""));
    assert_eq!(info.comm(), b"");
    assert_eq!(info.stat_text(), b"7 ()\n".to_vec());
}

#[test]
fn stat_line_carries_pid_and_parenthesised_comm_only() {
    let info = PidInfo::decode(&words([9, 1, 9, 9, 0, 0, 0, 0], b"brush"));
    assert_eq!(info.stat_text(), b"9 (brush)\n".to_vec());
}

#[test]
fn stat_comm_does_not_emit_control_bytes() {
    let info = PidInfo::decode(&words([9, 1, 9, 9, 0, 0, 0, 0], b"a\nb"));
    assert_eq!(info.stat_text(), b"9 (a?b)\n".to_vec());
}

#[test]
fn status_carries_only_sourced_fields() {
    let info = PidInfo::decode(&words([9, 1, 9, 9, 1000, 1001, 20, 21], b"brush"));
    assert_eq!(
        info.status_text(),
        b"Name:\tbrush\nTgid:\t9\nPid:\t9\nPPid:\t1\nUid:\t1000\t1001\nGid:\t20\t21\n".to_vec()
    );
}

#[test]
fn root_directory_starts_with_self_then_live_pids() {
    let packed = root_directory(&[1, 42]);
    let names: Vec<Vec<u8>> = DirEntryIter::new(&packed)
        .map(|entry| entry.expect("valid entry").name.to_vec())
        .collect();
    assert_eq!(
        names,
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
fn pid_directory_lists_stat_and_status() {
    let packed = pid_directory(7);
    let names: Vec<Vec<u8>> = DirEntryIter::new(&packed)
        .map(|entry| entry.expect("valid entry").name.to_vec())
        .collect();
    assert_eq!(
        names,
        vec![b"stat".to_vec(), b"status".to_vec(), b"io".to_vec()]
    );
}

#[test]
fn creation_context_pid_reads_the_kernel_record_offset() {
    let mut record = [0u8; 120];
    record[16..24].copy_from_slice(&42u64.to_le_bytes());
    assert_eq!(creation_context_pid(&record), Some(42));
    record[16..24].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(creation_context_pid(&record), None);
    assert_eq!(creation_context_pid(&record[..8]), None);
}

#[test]
fn an_oversized_name_is_rejected_not_truncated() {
    let mut out = Vec::new();
    assert!(!append_entry(&mut out, 1, DT_DIR, &[b'n'; 256]));
    assert!(out.is_empty());
}
