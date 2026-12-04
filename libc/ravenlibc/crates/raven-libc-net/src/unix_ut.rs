// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `AF_UNIX` seam tests.

use super::*;
use crate::ErrnoExt;
use crate::FakeNetd;
use raven_libc_abi::socket::{
    MSG_CTRUNC, MSG_TRUNC, SCM_RIGHTS, SOCK_DGRAM, SOCK_STREAM, SOL_SOCKET,
};

#[test]
fn no_unix_pair_is_eafnosupport() {
    assert_eq!(NoUnix.pair(SOCK_STREAM), Err(Errno::EAFNOSUPPORT));
    assert_eq!(NoUnix.pair(SOCK_DGRAM), Err(Errno::EAFNOSUPPORT));
}

#[test]
fn no_unix_bind_and_connect_are_eafnosupport() {
    assert_eq!(NoUnix.bind(b"/tmp/sock"), Err(Errno::EAFNOSUPPORT));
    assert_eq!(NoUnix.connect(b"/tmp/sock"), Err(Errno::EAFNOSUPPORT));
}

#[test]
fn no_unix_pair_flags_still_reports_eafnosupport() {
    assert_eq!(
        NoUnix.pair_flags(SOCK_STREAM, true, true),
        Err(Errno::EAFNOSUPPORT)
    );
}

#[test]
fn shutdown_selectors_roundtrip_the_posix_values() {
    assert_eq!(UnixShutdown::from_posix(0), Some(UnixShutdown::Read));
    assert_eq!(UnixShutdown::from_posix(1), Some(UnixShutdown::Write));
    assert_eq!(UnixShutdown::from_posix(2), Some(UnixShutdown::Both));
    assert_eq!(UnixShutdown::from_posix(3), None);
    assert_eq!(UnixShutdown::from_posix(-1), None);
    assert_eq!(UnixShutdown::Read.as_posix(), 0);
    assert_eq!(UnixShutdown::Write.as_posix(), 1);
    assert_eq!(UnixShutdown::Both.as_posix(), 2);
}

struct PairOnly;

impl UnixBackend for PairOnly {
    fn pair(&self, ty: i32) -> Result<(Sock, Sock), Errno> {
        Ok((Sock(ty as u32), Sock(1)))
    }

    fn bind(&self, _path: &[u8]) -> Result<Sock, Errno> {
        Err(Errno::EAFNOSUPPORT)
    }

    fn connect(&self, _path: &[u8]) -> Result<Sock, Errno> {
        Err(Errno::EAFNOSUPPORT)
    }
}

#[test]
fn default_pair_flags_delegates_to_pair() {
    assert_eq!(
        PairOnly.pair_flags(SOCK_STREAM, true, true),
        Ok((Sock(SOCK_STREAM as u32), Sock(1)))
    );
}

#[test]
fn default_data_operations_use_the_net_backend() {
    let fake = FakeNetd::new();
    let (left, right) = fake.pair(SOCK_STREAM).expect("pair");
    assert_eq!(UnixBackend::unix_write(&fake, &fake, left, b"ping"), Ok(4));
    let mut buffer = [0u8; 8];
    let done = UnixBackend::unix_read(&fake, &fake, right, &mut buffer).expect("read");
    assert_eq!(done.len, 4);
    assert_eq!(&buffer[..4], b"ping");
}

#[test]
fn default_control_and_peercred_are_unsupported() {
    let fake = FakeNetd::new();
    let (left, _right) = fake.pair(SOCK_STREAM).expect("pair");
    assert_eq!(
        UnixBackend::unix_sendmsg(&fake, &fake, left, b"x", &[], 0),
        Err(Errno::EOPNOTSUPP)
    );
    let mut buffer = [0u8; 1];
    assert_eq!(
        UnixBackend::unix_recvmsg(&fake, &fake, left, &mut buffer, 0, 0),
        Err(Errno::EOPNOTSUPP)
    );
    assert_eq!(fake.peercred(left), Err(Errno::EOPNOTSUPP));
}

#[test]
fn getpeereid_rejects_non_unix_sockets() {
    let fake = FakeNetd::new();
    let net = crate::Net::with_unix(fake.clone(), fake.clone(), fake.clone(), Some(fake.clone()));
    let fd = net
        .socket(raven_libc_abi::socket::AF_INET, SOCK_STREAM, 0)
        .expect("socket");
    assert_eq!(net.getpeereid(fd), Err(Errno::EOPNOTSUPP));
    let mut credential = [0u8; 12];
    assert_eq!(
        net.getsockopt(
            fd,
            raven_libc_abi::socket::SOL_SOCKET,
            raven_libc_abi::socket::SO_PEERCRED,
            &mut credential
        ),
        Err(Errno::EOPNOTSUPP)
    );
}

fn raw_record(handles: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    let length = crate::cmsg::HEADER_LEN.saturating_add(handles.len().saturating_mul(4));
    out.extend_from_slice(&(length as u32).to_le_bytes());
    out.extend_from_slice(&(SOL_SOCKET as u32).to_le_bytes());
    out.extend_from_slice(&(SCM_RIGHTS as u32).to_le_bytes());
    out.extend_from_slice(&(handles.len() as u32).to_le_bytes());
    for handle in handles {
        out.extend_from_slice(&handle.to_le_bytes());
    }
    out
}

#[test]
fn raw_ctrunc_is_translated_to_the_public_ctrunc_bit() {
    assert_eq!(public_recv_flags(RAW_MSG_CTRUNC), MSG_CTRUNC);
    assert_eq!(public_recv_flags(RAW_MSG_CTRUNC) & MSG_TRUNC, 0);
    assert_eq!(public_recv_flags(0), 0);
}

#[test]
fn raw_control_keeps_each_record_boundary() {
    let mut control = raw_record(&[7, 8]);
    control.extend_from_slice(&raw_record(&[9]));
    let parsed = parse_raw_records(&control, control.len(), 3).expect("parse");
    assert_eq!(parsed, vec![vec![7, 8], vec![9]]);
}

#[test]
fn raw_control_rejects_a_partial_record() {
    let control = raw_record(&[7]);
    assert_eq!(
        parse_raw_records(&control, control.len().saturating_sub(1), 1),
        Err(Errno::EPROTO)
    );
}

#[test]
fn raw_control_rejects_a_handle_count_mismatch() {
    let control = raw_record(&[7, 8]);
    assert_eq!(
        parse_raw_records(&control, control.len(), 1),
        Err(Errno::EPROTO)
    );
}
