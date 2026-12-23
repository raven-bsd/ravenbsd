// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Socket translation tests over the fake netd.

use alloc::rc::{Rc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use super::*;
use crate::ErrnoExt;
use crate::ReadDone;
use crate::fake::{FakeNetd, WireLog};
use crate::unix::{UnixBackend, UnixRecv};
use raven_libc_abi::socket::{
    AF_INET, AF_INET6, AF_ROUTE, AF_UNIX, MSG_CTRUNC, MSG_NOSIGNAL, MSG_OOB, MSG_TRUNC, PF_ROUTE,
    SO_ACCEPTCONN, SO_DOMAIN, SO_ERROR, SO_KEEPALIVE, SO_LINGER, SO_PROTOCOL, SO_RCVBUF,
    SO_RCVTIMEO, SO_REUSEPORT, SO_TYPE, SOCK_DGRAM, SOCK_NONBLOCK, SOCK_RAW, SOCK_STREAM,
    SOL_SOCKET,
};
use raven_libc_platform::Handle;
use raven_libc_platform::fd::{InheritedSocket, SocketEndpoint, SocketMeta};
use raven_proto_net::{Call, Endpoint, IfaceRequest, IfaceResponse, SockOpt};

fn net(caps: Caps) -> Net<FakeNetd, FakeNetd, FakeNetd, FakeNetd> {
    let fake = FakeNetd::with_caps(caps);
    Net::with_unix(fake.clone(), fake.clone(), fake.clone(), Some(fake))
}

fn net_without_unix(caps: Caps) -> Net<FakeNetd, FakeNetd, FakeNetd> {
    let fake = FakeNetd::with_caps(caps);
    Net::new(fake.clone(), fake.clone(), fake.clone())
}

fn addr(ip: [u8; 4], port: u16) -> Vec<u8> {
    let mut out = [0u8; 16];
    crate::write_sockaddr(&crate::SockAddr::In { ip, port }, &mut out);
    out.to_vec()
}

fn logs<U: crate::UnixBackend>(net: &Net<FakeNetd, FakeNetd, FakeNetd, U>) -> Vec<WireLog> {
    net.backend().log()
}

#[test]
fn socket_is_pending_today() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    assert_eq!(logs(&net), Vec::new());
    assert_eq!(net.poll_interest(fd), Err(Errno::EBADF));
}

#[test]
fn exec_meta_survives_the_original_fd_close() {
    let caps = Caps {
        bare_open: true,
        ..Caps::default()
    };
    let fake = FakeNetd::with_caps(caps);
    let net = Net::with_unix(fake.clone(), fake.clone(), fake.clone(), Some(fake.clone()));
    // sshd accepts, then dup2()s the accepted socket onto stdio and closes the original fd.
    // The OFD (and its netd file) still lives on the duplicated fd; the socket identity must
    // still be published by the table's OFD key, not by resolving the closed original fd.
    let ofd = 7u32;
    let mut rec = SocketRec::new(AF_INET, SOCK_STREAM, 6, SocketState::Connected, 4);
    rec.sock = Some(Sock(42));
    net.table.borrow_mut().insert(ofd, rec).expect("insert");
    assert!(fake.resolve(4).is_err(), "the original accepted fd is gone");
    net.sync_meta().unwrap();
    assert_eq!(
        fake.socket_meta(ofd),
        Some(crate::SocketMeta {
            domain: AF_INET,
            ty: SOCK_STREAM,
            proto: 6,
            state: SocketState::Connected.code(),
            local: None,
            peer: None,
        })
    );
}

#[test]
fn bare_socket_opens_immediately() {
    let caps = Caps {
        bare_open: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    assert_eq!(logs(&net), vec![WireLog::Open(b"net:tcp".to_vec())]);
    assert!(net.poll_interest(fd).is_ok());
}

#[test]
fn mptcp_socket_opens_immediately_without_bare_open() {
    let net = net_without_unix(Caps::default());
    let fd = net
        .socket(AF_INET, SOCK_STREAM, crate::mptcp::IPPROTO_MPTCP)
        .expect("mptcp socket");
    assert_eq!(logs(&net), vec![WireLog::Open(b"net:mptcp".to_vec())]);
    let mut protocol = [0u8; 4];
    let written = net
        .getsockopt(fd, SOL_SOCKET, SO_PROTOCOL, &mut protocol)
        .expect("protocol");
    assert_eq!(written, 4);
    assert_eq!(i32::from_ne_bytes(protocol), crate::mptcp::IPPROTO_MPTCP);
}

#[test]
fn mptcp_bind_reaches_the_server_and_listen_reports_the_assigned_port() {
    let net = net_without_unix(Caps::default());
    let fd = net
        .socket(AF_INET, SOCK_STREAM, crate::mptcp::IPPROTO_MPTCP)
        .expect("mptcp socket");
    let requested = addr([127, 0, 0, 1], 0);
    net.bind(fd, &requested).expect("bind port 0");
    let calls = logs(&net);
    assert!(
        calls.contains(&WireLog::Call(Call::Bind(Endpoint {
            ip: [127, 0, 0, 1],
            port: 0
        }))),
        "bind on the bare-opened MPTCP handle must reach netd: {calls:?}"
    );
    let mut out = [0u8; 16];
    assert_eq!(net.getsockname(fd, &mut out), Ok(16));
    let assigned = crate::parse_sockaddr(&out).expect("parse").port();
    assert_ne!(assigned, 0, "the server must assign the ephemeral port");
    net.listen(fd, 1).expect("listen on the assigned port");
    let calls = logs(&net);
    let bind_at = calls
        .iter()
        .position(|entry| matches!(entry, WireLog::Call(Call::Bind(_))))
        .expect("bind call on the wire");
    let listen_at = calls
        .iter()
        .position(|entry| matches!(entry, WireLog::Call(Call::Listen { .. })))
        .expect("listen call on the wire");
    assert!(bind_at < listen_at, "bind must precede listen: {calls:?}");
}

#[test]
fn mptcp_datagram_protocol_is_eprotonosupport() {
    let net = net_without_unix(Caps::default());
    assert_eq!(
        net.socket(AF_INET, SOCK_DGRAM, crate::mptcp::IPPROTO_MPTCP),
        Err(Errno::EPROTONOSUPPORT)
    );
    assert!(
        net.socket(AF_INET, SOCK_STREAM, crate::mptcp::IPPROTO_MPTCP)
            .is_ok()
    );
}

#[test]
fn mptcp_add_path_is_encoded_for_netd() {
    let fake = FakeNetd::with_caps(Caps::default());
    let net = Net::new(fake.clone(), fake.clone(), fake.clone());
    let fd = net
        .socket(AF_INET, SOCK_STREAM, crate::mptcp::IPPROTO_MPTCP)
        .expect("mptcp socket");
    let mut value = [0u8; 12];
    value[0] = AF_INET as u8;
    value[1] = 1;
    value
        .get_mut(4..8)
        .expect("addr")
        .copy_from_slice(&[10, 77, 2, 16]);
    net.setsockopt(
        fd,
        crate::mptcp::SOL_MPTCP,
        crate::mptcp::MPTCP_PM_CMD_ADD_ADDR,
        &value,
    )
    .expect("add path");
    let requests = fake.mptcp_requests();
    let request = requests.first().expect("request");
    assert_eq!(u16::from_le_bytes([request[0], request[1]]), 1);
    assert_eq!(u16::from_le_bytes([request[2], request[3]]), 4);
    assert_eq!(
        u16::from_le_bytes([request[4], request[5]]),
        crate::mptcp::OP_MPTCP_ADD_ADDR
    );
    let decoded = crate::mptcp::PmAddr::decode(request.get(6..).expect("payload")).expect("decode");
    assert_eq!(decoded.id, 1);
    assert_eq!(decoded.addr, [10, 77, 2, 16]);
}

#[test]
fn mptcp_info_reply_is_copied() {
    let fake = FakeNetd::with_caps(Caps::default());
    let net = Net::new(fake.clone(), fake.clone(), fake.clone());
    let fd = net
        .socket(AF_INET, SOCK_STREAM, crate::mptcp::IPPROTO_MPTCP)
        .expect("mptcp socket");
    let info = [2u8, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0];
    let mut reply = Vec::new();
    reply.extend_from_slice(&8u16.to_le_bytes());
    reply.extend_from_slice(&(info.len() as u16).to_le_bytes());
    reply.extend_from_slice(&info);
    fake.set_mptcp_reply(&reply);
    let mut out = [0u8; 12];
    let used = net
        .getsockopt(
            fd,
            crate::mptcp::SOL_MPTCP,
            crate::mptcp::MPTCP_INFO,
            &mut out,
        )
        .expect("info");
    assert_eq!(used, 12);
    assert_eq!(out, info);
}

#[test]
fn type_flags_and_errors() {
    let net = net_without_unix(Caps::default());
    let fd = net
        .socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0)
        .expect("socket");
    assert!(net.fds().resolve(fd).expect("resolve").nonblock);
    assert_eq!(
        net.socket(AF_INET, SOCK_STREAM, 99),
        Err(Errno::EPROTONOSUPPORT)
    );
    assert_eq!(net.socket(17, SOCK_STREAM, 0), Err(Errno::EAFNOSUPPORT));
    assert_eq!(
        net.socket(AF_INET6, SOCK_STREAM, 0),
        Err(Errno::EAFNOSUPPORT)
    );
}

#[test]
fn route_sockets_are_explicitly_unsupported() {
    // R31/O-abi-6 and PG-42: AF_ROUTE is a public constant, but this milestone has no route
    // provider. Every route socket request must fail EAFNOSUPPORT and must not open a dummy
    // descriptor or reach the backend.
    let net = net(Caps::default());
    for domain in [AF_ROUTE, PF_ROUTE] {
        for ty in [SOCK_RAW, SOCK_DGRAM] {
            assert_eq!(net.socket(domain, ty, 0), Err(Errno::EAFNOSUPPORT));
        }
    }
    assert_eq!(logs(&net), Vec::new());
}

#[test]
fn socketpair_default_and_fake() {
    let net = net(Caps::default());
    let pair = net.socketpair(AF_UNIX, SOCK_STREAM, 0).expect("pair");
    let mut out = [0u8; 16];
    net.sendmsg(pair[0], None, &[b"ping"], &[], 0)
        .expect("send");
    let mut buffer = [0u8; 8];
    let mut iov = [&mut buffer[..]];
    let received = net
        .recvmsg(pair[1], &mut out, &mut iov, &mut [], 0)
        .expect("recv");
    assert_eq!(received.len, 4);
    assert_eq!(&buffer[..4], b"ping");
    assert_eq!(
        net.socketpair(AF_INET, SOCK_STREAM, 0),
        Err(Errno::EAFNOSUPPORT)
    );
}

#[test]
fn bind_twice_and_family_mismatch() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    let address = addr([127, 0, 0, 1], 8080);
    net.bind(fd, &address).expect("bind");
    assert_eq!(net.bind(fd, &address), Err(Errno::EINVAL));
    let fd2 = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket2");
    let wrong = addr([127, 0, 0, 1], 1);
    let mut six = [0u8; 28];
    six[0] = 10;
    crate::write_sockaddr(
        &crate::SockAddr::In6 {
            ip: [0; 16],
            port: 1,
            scope: 0,
            flowinfo: 0,
        },
        &mut six,
    );
    assert_eq!(net.bind(fd2, &six), Err(Errno::EAFNOSUPPORT));
    let _ = wrong;
}

#[test]
fn pending_getsockname_returns_the_stored_local() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.bind(fd, &addr([10, 0, 0, 1], 1234)).expect("bind");
    let mut out = [0u8; 16];
    assert_eq!(net.getsockname(fd, &mut out), Ok(16));
    let parsed = crate::parse_sockaddr(&out).expect("parse");
    assert_eq!(parsed.port(), 1234);
    assert_eq!(parsed.ipv4(), Some([10, 0, 0, 1]));
}

#[test]
fn bind_port_zero_in_lazy_mode_stores_zero() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_DGRAM, 0).expect("socket");
    net.bind(fd, &addr([0, 0, 0, 0], 0)).expect("bind");
    let mut out = [0u8; 16];
    assert_eq!(net.getsockname(fd, &mut out), Ok(16));
    assert_eq!(crate::parse_sockaddr(&out).expect("parse").port(), 0);
}

#[test]
fn tcp_opt_out_precedes_ordinary_connect_and_listen() {
    use raven_libc_abi::netinet::{IPPROTO_TCP, TCP_NO_MPTCP};
    for listen in [false, true] {
        let net = net_without_unix(Caps::default());
        let fd = net.socket(AF_INET, SOCK_STREAM, 0).unwrap();
        let set = |value: i32| net.setsockopt(fd, IPPROTO_TCP, TCP_NO_MPTCP, &value.to_ne_bytes());
        assert_eq!(set(2), Err(Errno::EINVAL));
        set(1).unwrap();
        if listen {
            net.bind(fd, &addr([0; 4], 8080)).unwrap();
            net.listen(fd, 8).unwrap();
        } else {
            net.connect(fd, &addr([10, 0, 0, 2], 8080)).unwrap();
        }
        assert!(matches!(
            logs(&net).as_slice(),
            [
                WireLog::Open(_),
                WireLog::Call(Call::SetSockOpt {
                    opt: SockOpt::TcpNoMptcp,
                    value: 1
                }),
                WireLog::Call(Call::Listen { .. } | Call::Connect(_)),
                ..
            ]
        ));
    }
}

#[test]
fn tcp_client_wire_sequence() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &65_536i32.to_le_bytes())
        .expect("setopt");
    net.connect(fd, &addr([10, 0, 0, 2], 80)).expect("connect");
    assert_eq!(
        logs(&net),
        vec![
            WireLog::Open(b"net:tcp/10.0.0.2:80".to_vec()),
            WireLog::Call(Call::SetSockOpt {
                opt: SockOpt::RcvBuf,
                value: 65_536
            }),
            WireLog::Call(Call::Connect(Endpoint {
                ip: [10, 0, 0, 2],
                port: 80
            })),
            WireLog::Call(Call::GetSockOpt {
                opt: SockOpt::Error
            })
        ]
    );
    let mut out = [0u8; 16];
    assert_eq!(net.getpeername(fd, &mut out), Ok(16));
    assert_eq!(
        crate::parse_sockaddr(&out).expect("parse").ipv4(),
        Some([10, 0, 0, 2])
    );
}

#[test]
fn blocking_connect_on_a_fresh_handle_reports_the_refusal() {
    let fake = FakeNetd::with_caps(Caps::default());
    let net = Net::new(fake.clone(), fake.clone(), fake.clone());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    fake.refuse_next_connect();
    assert_eq!(
        net.connect(fd, &addr([10, 0, 0, 2], 80)),
        Err(Errno::ECONNREFUSED)
    );
}

#[test]
fn connect_port_zero_is_refused_without_open() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    assert_eq!(
        net.connect(fd, &addr([10, 0, 0, 2], 0)),
        Err(Errno::ECONNREFUSED)
    );
    assert!(logs(&net).is_empty());
}

#[test]
fn tcp_server_wire_sequence() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.bind(fd, &addr([0, 0, 0, 0], 8080)).expect("bind");
    net.listen(fd, 100).expect("listen");
    assert_eq!(
        logs(&net),
        vec![
            WireLog::Open(b"net:tcp/0.0.0.0:8080".to_vec()),
            WireLog::Call(Call::Listen { backlog: 100 })
        ]
    );
}

#[test]
fn backlog_clamping() {
    for (requested, expected) in [(0, 128), (-1, 128), (10_000, 4096), (4096, 4096)] {
        let net = net_without_unix(Caps::default());
        let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
        net.bind(fd, &addr([0, 0, 0, 0], 8081)).expect("bind");
        net.listen(fd, requested).expect("listen");
        let calls = logs(&net);
        assert!(calls.contains(&WireLog::Call(Call::Listen { backlog: expected })));
    }
}

#[test]
fn listen_errors() {
    let net = net_without_unix(Caps::default());
    let udp = net.socket(AF_INET, SOCK_DGRAM, 0).expect("udp");
    assert_eq!(net.listen(udp, 1), Err(Errno::EOPNOTSUPP));
    let tcp = net.socket(AF_INET, SOCK_STREAM, 0).expect("tcp");
    assert_eq!(net.listen(tcp, 1), Err(Errno::EINVAL));
}

#[test]
fn accept_requires_a_listener_and_valid_flags() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    let mut out = [0u8; 16];
    assert_eq!(net.accept(fd, &mut out, 0), Err(Errno::EINVAL));
    net.bind(fd, &addr([0, 0, 0, 0], 8082)).expect("bind");
    net.listen(fd, 1).expect("listen");
    assert_eq!(net.accept(fd, &mut out, 0x1000), Err(Errno::EINVAL));
}

#[test]
fn accept_two_round_trips_and_peer() {
    let net = net_without_unix(Caps::default());
    let listener = net.socket(AF_INET, SOCK_STREAM, 0).expect("listener");
    net.bind(listener, &addr([0, 0, 0, 0], 8083)).expect("bind");
    net.listen(listener, 1).expect("listen");
    let client = net.socket(AF_INET, SOCK_STREAM, 0).expect("client");
    net.connect(client, &addr([127, 0, 0, 1], 8083))
        .expect("connect");
    let mut out = [0u8; 16];
    let (accepted, name_len) = net.accept(listener, &mut out, 0).expect("accept");
    assert_eq!(name_len, 16);
    let calls = logs(&net);
    assert!(
        calls
            .iter()
            .any(|entry| matches!(entry, WireLog::Call(Call::Accept)))
    );
    assert!(
        calls
            .iter()
            .any(|entry| matches!(entry, WireLog::Call(Call::GetPeerName)))
    );
    assert!(net.poll_interest(accepted).is_ok());
}

#[test]
fn inherited_accepted_socket_keeps_its_peer_and_local() {
    let fake = FakeNetd::with_caps(Caps::default());
    let peer = Endpoint {
        ip: [10, 0, 2, 2],
        port: 40_000,
    };
    let local = Endpoint {
        ip: [10, 0, 2, 15],
        port: 22,
    };
    fake.push_inherited(InheritedSocket {
        fd: 7,
        ofd: 9,
        handle: Handle(0x55),
        status: 0,
        socket: SocketMeta {
            domain: AF_INET,
            ty: SOCK_STREAM,
            proto: 0,
            state: 5,
            local: Some(SocketEndpoint {
                ip: local.ip,
                port: local.port,
            }),
            peer: Some(SocketEndpoint {
                ip: peer.ip,
                port: peer.port,
            }),
        },
    });
    let net = Net::new(fake.clone(), fake.clone(), fake.clone());
    let mut out = [0u8; 16];
    assert_eq!(net.getpeername(7, &mut out), Ok(16));
    let parsed = crate::parse_sockaddr(&out).expect("peer");
    assert_eq!(parsed.ipv4(), Some(peer.ip));
    assert_eq!(parsed.port(), peer.port);

    let mut local_out = [0u8; 16];
    assert_eq!(net.getsockname(7, &mut local_out), Ok(16));
    let parsed = crate::parse_sockaddr(&local_out).expect("local");
    assert_eq!(parsed.ipv4(), Some(local.ip));
    assert_eq!(parsed.port(), local.port);
}

#[test]
fn connect_twice_is_eisconn() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.connect(fd, &addr([10, 0, 0, 2], 80)).expect("connect");
    assert_eq!(
        net.connect(fd, &addr([10, 0, 0, 2], 80)),
        Err(Errno::EISCONN)
    );
}

#[test]
fn nonblocking_connect_reports_einprogress_then_error_zero() {
    let net = net_without_unix(Caps::default());
    let fd = net
        .socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0)
        .expect("socket");
    assert_eq!(
        net.connect(fd, &addr([10, 0, 0, 2], 80)),
        Err(Errno::EINPROGRESS)
    );
    let mut value = [0xffu8; 4];
    assert_eq!(net.getsockopt(fd, SOL_SOCKET, SO_ERROR, &mut value), Ok(4));
    assert_eq!(i32::from_le_bytes(value), 0);
}

/// S174: a non-blocking connect that fails must read `ECONNREFUSED` from `SO_ERROR` once, then 0.
#[test]
fn so_error_reads_the_deferred_refusal_once() {
    let fake = FakeNetd::with_caps(Caps::default());
    let net = Net::new(fake.clone(), fake.clone(), fake.clone());
    let fd = net
        .socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0)
        .expect("socket");
    fake.refuse_next_connect();
    assert_eq!(
        net.connect(fd, &addr([10, 0, 0, 2], 80)),
        Err(Errno::EINPROGRESS)
    );
    let mut value = [0xffu8; 4];
    assert_eq!(net.getsockopt(fd, SOL_SOCKET, SO_ERROR, &mut value), Ok(4));
    assert_eq!(i32::from_le_bytes(value), i32::from(Errno::ECONNREFUSED.0));
    assert_eq!(net.getsockopt(fd, SOL_SOCKET, SO_ERROR, &mut value), Ok(4));
    assert_eq!(i32::from_le_bytes(value), 0);
}

/// S174: a loopback refusal that is already known at `CONNECT` still surfaces through SO_ERROR
/// for a non-blocking socket, even though the server has torn the socket down.
#[test]
fn nonblocking_immediate_refusal_is_deferred_to_so_error() {
    let fake = FakeNetd::with_caps(Caps::default());
    let net = Net::new(fake.clone(), fake.clone(), fake.clone());
    let fd = net
        .socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0)
        .expect("socket");
    fake.fail_next(crate::fake::FakeOp::Call, Errno::ECONNREFUSED);
    assert_eq!(
        net.connect(fd, &addr([127, 0, 0, 1], 9)),
        Err(Errno::EINPROGRESS)
    );
    let mut value = [0xffu8; 4];
    assert_eq!(net.getsockopt(fd, SOL_SOCKET, SO_ERROR, &mut value), Ok(4));
    assert_eq!(i32::from_le_bytes(value), i32::from(Errno::ECONNREFUSED.0));
    assert_eq!(net.getsockopt(fd, SOL_SOCKET, SO_ERROR, &mut value), Ok(4));
    assert_eq!(i32::from_le_bytes(value), 0);
}

#[test]
fn udp_sendto_two_destinations_one_open() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_DGRAM, 0).expect("socket");
    let first = addr([192, 0, 2, 7], 53);
    let second = addr([192, 0, 2, 8], 53);
    let sent = net
        .sendmsg(fd, Some(&first), &[b"dns"], &[], 0)
        .expect("first");
    assert_eq!(sent, 3);
    net.sendmsg(fd, Some(&second), &[b"x"], &[], 0)
        .expect("second");
    assert_eq!(
        logs(&net),
        vec![
            WireLog::Open(b"net:udp/192.0.2.7:53".to_vec()),
            WireLog::Write { len: 3, to: None },
            WireLog::Write {
                len: 1,
                to: Some(Endpoint {
                    ip: [192, 0, 2, 8],
                    port: 53
                })
            }
        ]
    );
}

#[test]
fn udp_send_without_destination_is_edestaddrreq() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_DGRAM, 0).expect("socket");
    let error = net.sendmsg(fd, None, &[b"x"], &[], 0).expect_err("send");
    assert_eq!(error.errno, Errno::EDESTADDRREQ);
}

#[test]
fn stream_round_trip_and_scatter() {
    let net = net_without_unix(Caps::default());
    let (listener, client, server) = connected_pair(&net, 8084);
    let _ = listener;
    let sent = net
        .sendmsg(client, None, &[b"abc", b"def", b"ghij"], &[], 0)
        .expect("send");
    assert_eq!(sent, 10);
    let mut first = [0u8; 4];
    let mut second = [0u8; 4];
    let mut third = [0u8; 4];
    let mut iov = [&mut first[..], &mut second[..], &mut third[..]];
    let received = net
        .recvmsg(server, &mut [], &mut iov, &mut [], 0)
        .expect("recv");
    assert_eq!(received.len, 10);
    assert_eq!(&first, b"abcd");
    assert_eq!(&second, b"efgh");
    assert_eq!(&third[..2], b"ij");
}

#[test]
fn stream_eof_after_peer_shutdown() {
    let net = net_without_unix(Caps::default());
    let (_listener, client, server) = connected_pair(&net, 8085);
    net.shutdown(client, 1).expect("shutdown");
    let mut buffer = [0u8; 8];
    let mut iov = [&mut buffer[..]];
    let received = net
        .recvmsg(server, &mut [], &mut iov, &mut [], 0)
        .expect("recv");
    assert_eq!(received.len, 0);
}

#[test]
fn epipe_raises_sigpipe_unless_nosignal() {
    let net = net_without_unix(Caps::default());
    let (_listener, client, _server) = connected_pair(&net, 8086);
    net.shutdown(client, 1).expect("shutdown");
    let error = net
        .sendmsg(client, None, &[b"x"], &[], 0)
        .expect_err("send");
    assert_eq!(error.errno, Errno::EPIPE);
    assert!(error.raise_sigpipe);
    let error = net
        .sendmsg(client, None, &[b"x"], &[], MSG_NOSIGNAL)
        .expect_err("send");
    assert_eq!(error.errno, Errno::EPIPE);
    assert!(!error.raise_sigpipe);
}

#[test]
fn send_errors_and_large_datagram() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_DGRAM, 0).expect("socket");
    assert_eq!(
        net.sendmsg(fd, None, &[b"x"], &[], MSG_OOB)
            .expect_err("oob")
            .errno,
        Errno::EOPNOTSUPP
    );
    let data = vec![0u8; 65_536];
    assert_eq!(
        net.sendmsg(fd, Some(&addr([192, 0, 2, 7], 53)), &[&data], &[], 0)
            .expect_err("big")
            .errno,
        Errno::EMSGSIZE
    );
}

#[test]
fn recv_rejects_oob_and_peeks_an_unconnected_socket() {
    // MSG_PEEK is emulated by the adapter now (see the peek tests below), so the
    // old capability gate is gone; an unconnected record still has no handle.
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_DGRAM, 0).expect("socket");
    let mut buffer = [0u8; 8];
    let mut iov = [&mut buffer[..]];
    assert_eq!(
        net.recvmsg(fd, &mut [], &mut iov, &mut [], MSG_PEEK),
        Err(Errno::ENOTCONN)
    );
    assert_eq!(
        net.recvmsg(fd, &mut [], &mut iov, &mut [], MSG_OOB),
        Err(Errno::EOPNOTSUPP)
    );
}

#[test]
fn options_record_and_error_clear() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    let mut value = [0u8; 4];
    assert_eq!(net.getsockopt(fd, SOL_SOCKET, SO_TYPE, &mut value), Ok(4));
    assert_eq!(i32::from_le_bytes(value), SOCK_STREAM);
    assert_eq!(net.getsockopt(fd, SOL_SOCKET, SO_DOMAIN, &mut value), Ok(4));
    assert_eq!(i32::from_le_bytes(value), AF_INET);
    assert_eq!(
        net.getsockopt(fd, SOL_SOCKET, SO_PROTOCOL, &mut value),
        Ok(4)
    );
    assert_eq!(i32::from_le_bytes(value), 6);
    assert_eq!(
        net.getsockopt(fd, SOL_SOCKET, SO_ACCEPTCONN, &mut value),
        Ok(4)
    );
    assert_eq!(i32::from_le_bytes(value), 0);
    assert_eq!(
        net.getsockopt(fd, SOL_SOCKET, 999, &mut value),
        Err(Errno::ENOPROTOOPT)
    );
    assert_eq!(
        net.getsockopt(fd, SOL_SOCKET, SO_ERROR, &mut [0u8; 3]),
        Err(Errno::EINVAL)
    );
}

#[test]
fn keepalive_linger_reuseport_change_provider() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.connect(fd, &addr([127, 0, 0, 1], 9199))
        .expect("connect");
    let cases: [(i32, Vec<u8>); 3] = [
        (SO_KEEPALIVE, 1i32.to_le_bytes().to_vec()),
        (SO_LINGER, [1, 0, 0, 0, 2, 0, 0, 0].to_vec()),
        (SO_REUSEPORT, 1i32.to_le_bytes().to_vec()),
    ];
    for (name, value) in cases {
        let before = logs(&net).len();
        let set = net.setsockopt(fd, SOL_SOCKET, name, &value);
        let provider_call = logs(&net)[before..]
            .iter()
            .any(|entry| matches!(entry, WireLog::Call(Call::SetSockOpt { .. })));
        match set {
            Ok(()) => assert!(
                provider_call,
                "option {name} returned success without reaching the provider"
            ),
            Err(Errno::ENOPROTOOPT) => {}
            Err(error) => panic!("option {name} returned unexpected {error:?}"),
        }
        let mut out = [0u8; 8];
        let got = net.getsockopt(fd, SOL_SOCKET, name, &mut out);
        if set == Err(Errno::ENOPROTOOPT) {
            assert_eq!(
                got,
                Err(Errno::ENOPROTOOPT),
                "option {name} get must fail when set failed"
            );
        } else {
            assert!(got.is_ok(), "option {name} set succeeded but get failed");
        }
    }
}

#[test]
fn stored_options_without_a_provider_consumer_are_rejected() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.connect(fd, &addr([127, 0, 0, 1], 9199))
        .expect("connect");
    net.setsockopt(fd, SOL_SOCKET, SO_KEEPALIVE, &1i32.to_le_bytes())
        .expect("SO_KEEPALIVE reaches the provider");
    let mut value = [0u8; 4];
    assert_eq!(
        net.getsockopt(fd, SOL_SOCKET, SO_KEEPALIVE, &mut value),
        Ok(4)
    );
    assert_eq!(i32::from_le_bytes(value), 1);
    assert!(logs(&net).iter().any(|entry| matches!(
        entry,
        WireLog::Call(Call::SetSockOpt {
            opt,
            value: 1
        }) if SockOpt::from_code(7) == Some(*opt)
    )));
    assert_eq!(
        net.setsockopt(fd, SOL_SOCKET, SO_LINGER, &[1, 0, 0, 0, 2, 0, 0, 0]),
        Err(Errno::ENOPROTOOPT)
    );
    let mut linger = [0u8; 8];
    assert_eq!(
        net.getsockopt(fd, SOL_SOCKET, SO_LINGER, &mut linger),
        Err(Errno::ENOPROTOOPT)
    );
    assert_eq!(
        net.setsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &1i32.to_le_bytes()),
        Err(Errno::ENOPROTOOPT)
    );
    assert_eq!(
        net.getsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &mut value),
        Err(Errno::ENOPROTOOPT)
    );
}

#[test]
fn timeout_option_storage() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    let mut value = [0u8; 16];
    value[..8].copy_from_slice(&0i64.to_le_bytes());
    value[8..].copy_from_slice(&50_000i64.to_le_bytes());
    net.setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &value)
        .expect("timeout");
    let mut out = [0u8; 16];
    assert_eq!(
        net.getsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &mut out),
        Ok(16)
    );
    assert_eq!(&out[8..], &50_000i64.to_le_bytes());
}

#[test]
fn sockatmark_and_shutdown_values() {
    let net = net_without_unix(Caps::default());
    let tcp = net.socket(AF_INET, SOCK_STREAM, 0).expect("tcp");
    assert_eq!(net.sockatmark(tcp), Ok(0));
    let udp = net.socket(AF_INET, SOCK_DGRAM, 0).expect("udp");
    assert_eq!(net.sockatmark(udp), Err(Errno::ENOTTY));
    assert_eq!(net.shutdown(tcp, 7), Err(Errno::EINVAL));
    assert_eq!(net.shutdown(tcp, 0), Err(Errno::ENOTCONN));
}

#[test]
fn poll_interest_and_revents_through_net() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.connect(fd, &addr([10, 0, 0, 2], 80)).expect("connect");
    let interest = net.poll_interest(fd).expect("interest");
    assert!(interest.read && interest.write);
    let ev = WaitItem {
        sock: interest.sock,
        got_read: true,
        got_write: true,
        ..WaitItem::default()
    };
    let revents = net.poll_revents(fd, 0x7, &ev) as u16;
    assert_ne!(revents & raven_libc_abi::poll::POLLIN as u16, 0);
    assert_ne!(revents & raven_libc_abi::poll::POLLOUT as u16, 0);
}

#[test]
fn iface_methods_on_net() {
    let net = net_without_unix(Caps::default());
    assert_eq!(net.if_nametoindex(b"lo"), Ok(1));
    let mut name = [0u8; 16];
    assert_eq!(net.if_indextoname(2, &mut name), Ok(4));
    assert_eq!(net.if_nameindex().expect("nameindex").len(), 2);
    assert_eq!(net.getifaddrs().expect("getifaddrs").len(), 2);
}

#[test]
fn dns_io_and_probe_types_are_available() {
    let net = net_without_unix(Caps::default());
    let _dns = net.dns_io();
    let _probe = net.probe();
    let _names = net.ifnames();
}

fn connected_pair(net: &Net<FakeNetd, FakeNetd, FakeNetd>, port: u16) -> (i32, i32, i32) {
    let listener = net.socket(AF_INET, SOCK_STREAM, 0).expect("listener");
    net.bind(listener, &addr([0, 0, 0, 0], port)).expect("bind");
    net.listen(listener, 1).expect("listen");
    let client = net.socket(AF_INET, SOCK_STREAM, 0).expect("client");
    net.connect(client, &addr([127, 0, 0, 1], port))
        .expect("connect");
    let mut out = [0u8; 16];
    let (server, _) = net.accept(listener, &mut out, 0).expect("accept");
    (listener, client, server)
}

#[test]
fn blocking_receive_times_out_with_the_stored_deadline() {
    let net = net_without_unix(Caps {
        bare_open: true,
        ..Caps::default()
    });
    let fd = net.socket(AF_INET, SOCK_DGRAM, 0).expect("socket");
    net.bind(fd, &addr([0, 0, 0, 0], 9100)).expect("bind");
    let mut value = [0u8; 16];
    value[8..].copy_from_slice(&50_000i64.to_le_bytes());
    net.setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &value)
        .expect("timeout");
    let before = net.env().monotonic_ms();
    let mut buffer = [0u8; 8];
    let mut iov = [&mut buffer[..]];
    assert_eq!(
        net.recvmsg(fd, &mut [], &mut iov, &mut [], 0),
        Err(Errno::EAGAIN)
    );
    assert!(net.env().monotonic_ms().saturating_sub(before) >= 50);
}

#[test]
fn waitall_loops_over_short_reads() {
    let net = net_without_unix(Caps::default());
    net.backend().set_max_read(1);
    let (_listener, client, server) = connected_pair(&net, 9101);
    net.sendmsg(client, None, &[b"abcd"], &[], 0).expect("send");
    let mut buffer = [0u8; 4];
    let mut iov = [&mut buffer[..]];
    let received = net
        .recvmsg(server, &mut [], &mut iov, &mut [], MSG_WAITALL)
        .expect("recv");
    assert_eq!(received.len, 4);
    assert_eq!(&buffer[..4], b"abcd");
}

#[test]
fn peek_is_gated_by_the_capability_and_does_not_consume() {
    let caps = Caps {
        bare_open: true,
        peek_flag: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    let fd = net.socket(AF_INET, SOCK_DGRAM, 0).expect("socket");
    net.bind(fd, &addr([0, 0, 0, 0], 9102)).expect("bind");
    net.backend().inject_datagram(
        9102,
        Endpoint {
            ip: [192, 0, 2, 7],
            port: 53,
        },
        b"peek",
    );
    let mut first = [0u8; 8];
    let mut iov = [&mut first[..]];
    let peeked = net
        .recvmsg(fd, &mut [], &mut iov, &mut [], MSG_PEEK)
        .expect("peek");
    assert_eq!(peeked.len, 4);
    assert_eq!(&first[..4], b"peek");
    let mut second = [0u8; 8];
    let mut iov = [&mut second[..]];
    let received = net
        .recvmsg(fd, &mut [], &mut iov, &mut [], 0)
        .expect("recv");
    assert_eq!(received.len, 4);
    assert_eq!(&second[..4], b"peek");
}

#[test]
fn truncation_flag_is_gated_by_the_capability() {
    let caps = Caps {
        bare_open: true,
        udp_trunc_flag: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    let receiver = net.socket(AF_INET, SOCK_DGRAM, 0).expect("receiver");
    net.bind(receiver, &addr([0, 0, 0, 0], 9103)).expect("bind");
    net.backend().inject_datagram(
        9103,
        Endpoint {
            ip: [192, 0, 2, 7],
            port: 53,
        },
        &[1u8; 32],
    );
    let mut small = [0u8; 8];
    let mut iov = [&mut small[..]];
    let received = net
        .recvmsg(receiver, &mut [], &mut iov, &mut [], 0)
        .expect("recv");
    assert_eq!(received.len, 8);
    assert_ne!(received.flags & MSG_TRUNC, 0);
}

#[test]
fn peek_is_emulated_when_the_backend_has_no_peek_capability() {
    // The net scheme has no READ_PEEK; a POSIX client (GNU wget fd_read_hunk)
    // still expects MSG_PEEK to return the available bytes without consuming
    // them.  The adapter buffers them and the next read drains that buffer.
    let net = net_without_unix(Caps::default());
    let (_listener, client, server) = connected_pair(&net, 9105);
    net.sendmsg(client, None, &[b"peek"], &[], 0).expect("send");
    let mut first = [0u8; 8];
    let mut iov = [&mut first[..]];
    let peeked = net
        .recvmsg(server, &mut [], &mut iov, &mut [], MSG_PEEK)
        .expect("peek");
    assert_eq!(peeked.len, 4);
    assert_eq!(&first[..4], b"peek");
    let mut second = [0u8; 8];
    let mut iov = [&mut second[..]];
    let received = net
        .recvmsg(server, &mut [], &mut iov, &mut [], 0)
        .expect("recv");
    assert_eq!(received.len, 4);
    assert_eq!(&second[..4], b"peek");
}

#[test]
fn a_second_peek_repeats_the_buffered_bytes() {
    let net = net_without_unix(Caps::default());
    let (_listener, client, server) = connected_pair(&net, 9106);
    net.sendmsg(client, None, &[b"peek"], &[], 0).expect("send");
    for _ in 0..2 {
        let mut buffer = [0u8; 8];
        let mut iov = [&mut buffer[..]];
        let peeked = net
            .recvmsg(server, &mut [], &mut iov, &mut [], MSG_PEEK)
            .expect("peek");
        assert_eq!(peeked.len, 4);
        assert_eq!(&buffer[..4], b"peek");
    }
}

#[test]
fn restart_surfaces_econnreset() {
    let net = net_without_unix(Caps::default());
    let (_listener, _client, server) = connected_pair(&net, 9104);
    net.backend().restart_netd();
    let mut buffer = [0u8; 8];
    let mut iov = [&mut buffer[..]];
    assert_eq!(
        net.recvmsg(server, &mut [], &mut iov, &mut [], 0),
        Err(Errno::ECONNRESET)
    );
}

#[test]
fn bare_bind_port_zero_gets_two_distinct_ports() {
    let caps = Caps {
        bare_open: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    let first = net.socket(AF_INET, SOCK_DGRAM, 0).expect("first");
    let second = net.socket(AF_INET, SOCK_DGRAM, 0).expect("second");
    net.bind(first, &addr([0, 0, 0, 0], 0)).expect("bind1");
    net.bind(second, &addr([0, 0, 0, 0], 0)).expect("bind2");
    let mut a = [0u8; 16];
    let mut b = [0u8; 16];
    net.getsockname(first, &mut a).expect("name1");
    net.getsockname(second, &mut b).expect("name2");
    let port_a = crate::parse_sockaddr(&a).expect("parse1").port();
    let port_b = crate::parse_sockaddr(&b).expect("parse2").port();
    assert!((49_152..=65_535).contains(&port_a));
    assert!((49_152..=65_535).contains(&port_b));
    assert_ne!(port_a, port_b);
}

#[test]
fn bare_connect_uses_the_call_operation() {
    let caps = Caps {
        bare_open: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.connect(fd, &addr([10, 0, 0, 2], 80)).expect("connect");
    assert!(logs(&net).iter().any(|entry| matches!(
        entry,
        WireLog::Call(Call::Connect(Endpoint {
            ip: [10, 0, 0, 2],
            port: 80
        }))
    )));
}

#[test]
fn probe_route_failure_and_loopback() {
    use raven_libc_resolv::{IpAddr, Probe, SockAddr};
    let caps = Caps {
        bare_open: true,
        udp_route_fail: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    net.backend().fail_routes();
    let probe = net.probe();
    assert_eq!(
        probe.udp_route(&SockAddr::new(IpAddr::V4([10, 9, 9, 9]), 53)),
        None
    );
    assert_eq!(
        probe.udp_route(&SockAddr::new(IpAddr::V4([127, 0, 0, 1]), 53)),
        None
    );
}

#[test]
fn unix_named_bind_and_control_are_unsupported() {
    let net = net(Caps::default());
    let fd = net.socketpair(AF_UNIX, SOCK_STREAM, 0).expect("pair");
    let mut path_bytes = [0u8; crate::addr::SUN_PATH_LEN];
    path_bytes[..4].copy_from_slice(b"/tmp");
    let mut path = [0u8; 6];
    crate::write_sockaddr(
        &crate::SockAddr::Un {
            path: path_bytes,
            len: 4,
        },
        &mut path,
    );
    assert_eq!(net.bind(fd[0], &path), Err(Errno::EAFNOSUPPORT));
    let error = net
        .sendmsg(fd[0], None, &[b"x"], &[0u8; 24], 0)
        .expect_err("control");
    assert_eq!(error.errno, Errno::EOPNOTSUPP);
}

#[test]
fn default_no_unix_backend_rejects_pairs() {
    let net = net_without_unix(Caps::default());
    assert_eq!(
        net.socketpair(AF_UNIX, SOCK_STREAM, 0),
        Err(Errno::EAFNOSUPPORT)
    );
}

#[test]
fn dontwait_never_blocks() {
    let net = net_without_unix(Caps::default());
    let (_listener, _client, server) = connected_pair(&net, 9105);
    let before = net.env().monotonic_ms();
    let mut buffer = [0u8; 4];
    let mut iov = [&mut buffer[..]];
    assert_eq!(
        net.recvmsg(server, &mut [], &mut iov, &mut [], MSG_DONTWAIT),
        Err(Errno::EAGAIN)
    );
    assert_eq!(net.env().monotonic_ms(), before);
}

#[test]
fn getsockname_truncation_and_unconnected_peer() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.bind(fd, &addr([10, 0, 0, 1], 1234)).expect("bind");
    let mut small = [0u8; 4];
    assert_eq!(net.getsockname(fd, &mut small), Ok(16));
    assert_eq!(small, [16, 2, 4, 210]);
    assert_eq!(net.getpeername(fd, &mut small), Err(Errno::ENOTCONN));
}

#[test]
fn option_errors_are_explicit() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    assert_eq!(
        net.setsockopt(fd, SOL_SOCKET, 999, &0i32.to_le_bytes()),
        Err(Errno::ENOPROTOOPT)
    );
    assert_eq!(
        net.setsockopt(fd, 999, SO_RCVBUF, &0i32.to_le_bytes()),
        Err(Errno::ENOPROTOOPT)
    );
    assert_eq!(
        net.setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &[0u8; 3]),
        Err(Errno::EINVAL)
    );
    assert_eq!(
        net.setsockopt(fd, 6, 30, &0i32.to_le_bytes()),
        Err(Errno::ENOPROTOOPT)
    );
    assert_eq!(
        net.setsockopt(fd, 41, 26, &0i32.to_le_bytes()),
        Err(Errno::ENOPROTOOPT)
    );
    assert_eq!(
        net.setsockopt(fd, SOL_SOCKET, 17, &[0u8; 12]),
        Err(Errno::ENOPROTOOPT)
    );
}

#[test]
fn ipv6_v6only_is_stored_with_the_capability() {
    let caps = Caps {
        ipv6: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    let fd = net.socket(AF_INET6, SOCK_STREAM, 0).expect("socket");
    net.setsockopt(fd, 41, 26, &1i32.to_le_bytes())
        .expect("v6only");
    let mut value = [0u8; 4];
    assert_eq!(net.getsockopt(fd, 41, 26, &mut value), Ok(4));
    assert_eq!(i32::from_le_bytes(value), 1);
}

#[test]
fn accept_flags_are_applied_to_the_new_fd() {
    let net = net_without_unix(Caps::default());
    let listener = net.socket(AF_INET, SOCK_STREAM, 0).expect("listener");
    net.bind(listener, &addr([0, 0, 0, 0], 9106)).expect("bind");
    net.listen(listener, 1).expect("listen");
    let client = net.socket(AF_INET, SOCK_STREAM, 0).expect("client");
    net.connect(client, &addr([127, 0, 0, 1], 9106))
        .expect("connect");
    let mut out = [0u8; 16];
    let (accepted, _) = net
        .accept(listener, &mut out, SOCK_NONBLOCK)
        .expect("accept");
    let info = net.fds().resolve(accepted).expect("resolve");
    assert!(info.nonblock);
}

#[test]
fn truncation_flag_absent_without_the_capability() {
    let net = net_without_unix(Caps {
        bare_open: true,
        ..Caps::default()
    });
    let fd = net.socket(AF_INET, SOCK_DGRAM, 0).expect("socket");
    net.bind(fd, &addr([0, 0, 0, 0], 9107)).expect("bind");
    net.backend().inject_datagram(
        9107,
        Endpoint {
            ip: [192, 0, 2, 7],
            port: 53,
        },
        &[1u8; 32],
    );
    let mut small = [0u8; 8];
    let mut iov = [&mut small[..]];
    let received = net
        .recvmsg(fd, &mut [], &mut iov, &mut [], 0)
        .expect("recv");
    assert_eq!(received.flags & MSG_TRUNC, 0);
}

#[test]
fn all_wire_options_reach_the_backend_in_call_order() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.setsockopt(fd, SOL_SOCKET, 2, &1i32.to_le_bytes())
        .expect("reuse");
    net.setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &4096i32.to_le_bytes())
        .expect("rcv");
    net.setsockopt(fd, SOL_SOCKET, 7, &8192i32.to_le_bytes())
        .expect("snd");
    net.setsockopt(fd, 6, 1, &1i32.to_le_bytes())
        .expect("nodelay");
    net.connect(fd, &addr([10, 0, 0, 2], 80)).expect("connect");
    let calls: Vec<_> = logs(&net)
        .into_iter()
        .filter_map(|entry| match entry {
            WireLog::Call(call) => Some(call),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        vec![
            Call::SetSockOpt {
                opt: SockOpt::ReuseAddr,
                value: 1
            },
            Call::SetSockOpt {
                opt: SockOpt::RcvBuf,
                value: 4096
            },
            Call::SetSockOpt {
                opt: SockOpt::SndBuf,
                value: 8192
            },
            Call::SetSockOpt {
                opt: SockOpt::TcpNoDelay,
                value: 1
            },
            Call::Connect(Endpoint {
                ip: [10, 0, 0, 2],
                port: 80
            }),
            Call::GetSockOpt {
                opt: SockOpt::Error
            }
        ]
    );
}

#[test]
fn ip_tos_is_wired_validated_and_read_back() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.setsockopt(
        fd,
        raven_libc_abi::netinet::IPPROTO_IP,
        raven_libc_abi::netinet::IP_TOS,
        &184i32.to_le_bytes(),
    )
    .expect("IP_TOS 0xb8");
    let mut value = [0u8; 4];
    let read = net
        .getsockopt(
            fd,
            raven_libc_abi::netinet::IPPROTO_IP,
            raven_libc_abi::netinet::IP_TOS,
            &mut value,
        )
        .expect("read IP_TOS");
    assert_eq!(read, 4);
    assert_eq!(i32::from_le_bytes(value), 184);
    for invalid in [-1i32, 256i32] {
        assert_eq!(
            net.setsockopt(
                fd,
                raven_libc_abi::netinet::IPPROTO_IP,
                raven_libc_abi::netinet::IP_TOS,
                &invalid.to_le_bytes(),
            ),
            Err(Errno::EINVAL),
            "{invalid}"
        );
    }
    net.connect(fd, &addr([10, 0, 0, 2], 80)).expect("connect");
    assert!(logs(&net).iter().any(|entry| matches!(
        entry,
        WireLog::Call(Call::SetSockOpt {
            opt,
            value: 184
        }) if SockOpt::from_code(6) == Some(*opt)
    )));
}

#[test]
fn ipv6_addresses_are_rejected_even_with_the_capability() {
    let caps = Caps {
        ipv6: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    let fd = net.socket(AF_INET6, SOCK_STREAM, 0).expect("socket");
    let mut six = [0u8; 28];
    six[0] = 10;
    six[3] = 80;
    crate::write_sockaddr(
        &crate::SockAddr::In6 {
            ip: [0; 16],
            port: 80,
            scope: 0,
            flowinfo: 0,
        },
        &mut six,
    );
    assert_eq!(net.connect(fd, &six), Err(Errno::EAFNOSUPPORT));
    assert_eq!(net.bind(fd, &six), Err(Errno::EAFNOSUPPORT));
}

#[test]
fn stored_local_port_orders_open_bind_then_options() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.bind(fd, &addr([10, 0, 0, 5], 1234)).expect("bind");
    net.setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &4096i32.to_le_bytes())
        .expect("opt");
    net.connect(fd, &addr([10, 0, 0, 2], 80)).expect("connect");
    let entries = logs(&net);
    assert!(matches!(entries.first(), Some(WireLog::Open(_))));
    assert!(matches!(
        entries.get(1),
        Some(WireLog::Call(Call::Bind(Endpoint { port: 1234, .. })))
    ));
    assert!(matches!(
        entries.get(2),
        Some(WireLog::Call(Call::SetSockOpt {
            opt: SockOpt::RcvBuf,
            ..
        }))
    ));
}

#[test]
fn lazy_socket_binds_and_listens() {
    let net = net_without_unix(Caps::default());
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    net.bind(fd, &addr([0, 0, 0, 0], 22)).expect("bind");
    net.listen(fd, 128).expect("listen");
    assert!(net.poll_interest(fd).is_ok());
}

#[test]
fn refresh_handles_replaces_a_stale_socket_cache() {
    let caps = Caps {
        bare_open: true,
        ..Caps::default()
    };
    let net = net_without_unix(caps);
    let fd = net.socket(AF_INET, SOCK_STREAM, 0).expect("socket");
    let info = net.fds().resolve(fd).expect("resolve");
    let live = info.sock.expect("live handle");
    {
        let mut table = net.table.borrow_mut();
        let record = table.get_mut(info.ofd).expect("record");
        record.sock = Some(Sock(live.0.wrapping_add(1000)));
    }
    net.refresh_handles();
    assert_eq!(
        net.table.borrow().get(info.ofd).expect("record").sock,
        Some(live)
    );
}

/// An `AF_UNIX` backend that returns one canned receive result.
struct FixedUnix {
    inner: FakeNetd,
    next: RefCell<Option<UnixRecv>>,
}

impl UnixBackend for FixedUnix {
    fn pair(&self, ty: i32) -> Result<(Sock, Sock), Errno> {
        self.inner.pair(ty)
    }

    fn bind(&self, _path: &[u8]) -> Result<Sock, Errno> {
        Err(Errno::EAFNOSUPPORT)
    }

    fn connect(&self, _path: &[u8]) -> Result<Sock, Errno> {
        Err(Errno::EAFNOSUPPORT)
    }

    fn unix_recvmsg<B: crate::NetBackend + ?Sized>(
        &self,
        _backend: &B,
        _sock: Sock,
        _data: &mut [u8],
        _control_capacity: usize,
        _flags: i32,
    ) -> Result<UnixRecv, Errno> {
        self.next.borrow_mut().take().ok_or(Errno::EAGAIN)
    }
}

#[test]
fn unix_receive_propagates_control_truncation() {
    let fake = FakeNetd::with_caps(Caps::default());
    let unix = FixedUnix {
        inner: fake.clone(),
        next: RefCell::new(Some(UnixRecv {
            len: 1,
            control: Vec::new(),
            flags: MSG_CTRUNC,
        })),
    };
    let net = Net::with_unix(fake.clone(), fake.clone(), fake.clone(), Some(unix));
    let pair = net.socketpair(AF_UNIX, SOCK_STREAM, 0).expect("pair");
    let mut data = [0u8; 4];
    let mut iov = [&mut data[..]];
    let mut control = [0u8; 24];
    let reply = net
        .recvmsg(pair[1], &mut [], &mut iov, &mut control, 0)
        .expect("recv");
    assert_eq!(reply.len, 1);
    assert_eq!(reply.flags, MSG_CTRUNC);
    assert_eq!(reply.flags & MSG_TRUNC, 0);
}

/// An `AF_UNIX` backend whose control send reports `EAGAIN` for its first attempts.
struct RetryControlSendUnix {
    inner: FakeNetd,
    attempts: Cell<usize>,
    eagain: Cell<usize>,
}

impl UnixBackend for RetryControlSendUnix {
    fn pair(&self, ty: i32) -> Result<(Sock, Sock), Errno> {
        self.inner.pair(ty)
    }

    fn bind(&self, _path: &[u8]) -> Result<Sock, Errno> {
        Err(Errno::EAFNOSUPPORT)
    }

    fn connect(&self, _path: &[u8]) -> Result<Sock, Errno> {
        Err(Errno::EAFNOSUPPORT)
    }

    fn unix_sendmsg<B: crate::NetBackend + ?Sized>(
        &self,
        _backend: &B,
        _sock: Sock,
        data: &[u8],
        _control: &[u8],
        _flags: i32,
    ) -> Result<usize, Errno> {
        self.attempts.set(self.attempts.get().saturating_add(1));
        let remaining = self.eagain.get();
        if remaining != 0 {
            self.eagain.set(remaining.saturating_sub(1));
            Err(Errno::EAGAIN)
        } else {
            Ok(data.len())
        }
    }
}

fn retry_control_net(eagain: usize) -> Net<FakeNetd, FakeNetd, FakeNetd, RetryControlSendUnix> {
    let fake = FakeNetd::with_caps(Caps::default());
    let unix = RetryControlSendUnix {
        inner: fake.clone(),
        attempts: Cell::new(0),
        eagain: Cell::new(eagain),
    };
    Net::with_unix(fake.clone(), fake.clone(), fake.clone(), Some(unix))
}

#[test]
fn blocking_unix_control_send_waits_and_retries_after_eagain() {
    let net = retry_control_net(1);
    let pair = net.socketpair(AF_UNIX, SOCK_STREAM, 0).expect("pair");
    let control = [0u8; 24];
    let sent = net
        .sendmsg(pair[0], None, &[b"x"], &control, 0)
        .expect("control send");
    assert_eq!(sent, 1);
    assert_eq!(
        net.unix.as_ref().expect("unix backend").attempts.get(),
        2,
        "a blocking control send retries after the provider reports EAGAIN"
    );
}

#[test]
fn nonblocking_unix_control_send_returns_eagain_without_waiting() {
    let net = retry_control_net(1);
    let pair = net
        .socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0)
        .expect("pair");
    let control = [0u8; 24];
    let error = net
        .sendmsg(pair[0], None, &[b"x"], &control, 0)
        .expect_err("control send");
    assert_eq!(error.errno, Errno::EAGAIN);
    assert!(!error.raise_sigpipe);
    assert_eq!(
        net.unix.as_ref().expect("unix backend").attempts.get(),
        1,
        "a nonblocking control send must not wait or retry"
    );
}

/// A second `Net` call made from inside the backend, on another socket.
trait Reenter {
    fn reenter(&self, fd: i32) -> Result<(), Errno>;
}

impl Reenter for Net<ReentrantBackend, FakeNetd, FakeNetd> {
    fn reenter(&self, fd: i32) -> Result<(), Errno> {
        let mut timeout = [0u8; 16];
        timeout[8..].copy_from_slice(&5_000i64.to_le_bytes());
        self.setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout)
    }
}

/// A fake backend that re-enters `Net` after one `CALL` or `WAIT`.
///
/// The re-entry happens after the inner fake released its own state borrow, so a failure is
/// the socket table borrow and not a test-double borrow.
#[derive(Clone)]
struct ReentrantBackend {
    inner: FakeNetd,
    net: Rc<RefCell<Option<Weak<dyn Reenter>>>>,
    call_target: Rc<Cell<i32>>,
    call_armed: Rc<Cell<bool>>,
    wait_target: Rc<Cell<i32>>,
    wait_armed: Rc<Cell<bool>>,
    last_reentry: Rc<RefCell<Option<Result<(), Errno>>>>,
}

impl ReentrantBackend {
    fn new(inner: FakeNetd) -> Self {
        Self {
            inner,
            net: Rc::new(RefCell::new(None)),
            call_target: Rc::new(Cell::new(0)),
            call_armed: Rc::new(Cell::new(false)),
            wait_target: Rc::new(Cell::new(0)),
            wait_armed: Rc::new(Cell::new(false)),
            last_reentry: Rc::new(RefCell::new(None)),
        }
    }

    fn reenter(&self, target: &Cell<i32>, armed: &Cell<bool>) {
        if !armed.replace(false) {
            return;
        }
        let weak = self.net.borrow().clone();
        if let Some(net) = weak.and_then(|net| net.upgrade()) {
            *self.last_reentry.borrow_mut() = Some(net.reenter(target.get()));
        }
    }
}

impl NetBackend for ReentrantBackend {
    fn caps(&self) -> Caps {
        self.inner.caps()
    }

    fn open(&self, path: &str) -> Result<Sock, Errno> {
        self.inner.open(path)
    }

    fn read(&self, s: Sock, buf: &mut [u8]) -> Result<ReadDone, Errno> {
        self.inner.read(s, buf)
    }

    fn write(&self, s: Sock, data: &[u8], to: Option<Endpoint>) -> Result<usize, Errno> {
        self.inner.write(s, data, to)
    }

    fn call(&self, s: Sock, c: Call) -> Result<CallReply, Errno> {
        let result = self.inner.call(s, c);
        self.reenter(&self.call_target, &self.call_armed);
        result
    }

    fn close(&self, s: Sock) {
        self.inner.close(s);
    }

    fn wait(&self, items: &mut [WaitItem], timeout_ms: Option<u64>) -> Result<usize, Errno> {
        let result = self.inner.wait(items, timeout_ms);
        self.reenter(&self.wait_target, &self.wait_armed);
        result
    }

    fn iface(&self, req: IfaceRequest) -> Result<IfaceResponse, Errno> {
        self.inner.iface(req)
    }

    fn mptcp_control(&self, s: Sock, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        self.inner.mptcp_control(s, request, reply)
    }
}

#[test]
fn independent_socket_calls_do_not_race() {
    let inner = FakeNetd::with_caps(Caps::default());
    let backend = ReentrantBackend::new(inner.clone());
    let net = Rc::new(Net::new(backend.clone(), inner.clone(), inner.clone()));
    let as_reenter: Rc<dyn Reenter> = net.clone();
    let weak: Weak<dyn Reenter> = Rc::downgrade(&as_reenter);
    *backend.net.borrow_mut() = Some(weak);

    let listener = net.socket(AF_INET, SOCK_STREAM, 0).expect("listener");
    net.bind(listener, &addr([0, 0, 0, 0], 9200)).expect("bind");
    net.listen(listener, 1).expect("listen");
    let client = net.socket(AF_INET, SOCK_STREAM, 0).expect("client");
    net.connect(client, &addr([127, 0, 0, 1], 9200))
        .expect("connect");
    let mut name = [0u8; 16];
    let (server, _) = net.accept(listener, &mut name, 0).expect("accept");

    // One socket is inside a backend CALL; the other socket sets an option. The shared table
    // borrow must not be held here. On the unfixed tree this panics with BorrowMutError.
    backend.call_target.set(server);
    backend.call_armed.set(true);
    let mut error = [0u8; 4];
    let written = net
        .getsockopt(client, SOL_SOCKET, SO_ERROR, &mut error)
        .expect("getsockopt");
    assert_eq!(written, 4);
    assert_eq!(i32::from_ne_bytes(error), 0);
    assert_eq!(&*backend.last_reentry.borrow(), &Some(Ok(())));
    let mut reentered = [0u8; 16];
    net.getsockopt(server, SOL_SOCKET, SO_RCVTIMEO, &mut reentered)
        .expect("reentered timeout");
    assert_eq!(&reentered[8..], &5_000i64.to_le_bytes());

    // One socket is inside a blocking wait; the other socket still proceeds.
    let mut timeout = [0u8; 16];
    timeout[8..].copy_from_slice(&5_000i64.to_le_bytes());
    net.setsockopt(server, SOL_SOCKET, SO_RCVTIMEO, &timeout)
        .expect("timeout");
    *backend.last_reentry.borrow_mut() = None;
    backend.wait_target.set(client);
    backend.wait_armed.set(true);
    let mut buffer = [0u8; 8];
    let mut iov = [&mut buffer[..]];
    assert_eq!(
        net.recvmsg(server, &mut [], &mut iov, &mut [], 0),
        Err(Errno::EAGAIN)
    );
    assert_eq!(&*backend.last_reentry.borrow(), &Some(Ok(())));
}
