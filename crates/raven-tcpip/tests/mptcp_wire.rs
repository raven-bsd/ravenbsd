// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Decode the actual segments emitted by the TCP stack. The scripted peer
//! supplies only Ethernet frames; no mapping side channel is used.
#![cfg(all(feature = "mptcp", feature = "testutil"))]
mod common;
use common::{A, B, address, inject_segment_with_options, pair};
use raven_mptcp::{
    DataSequenceSignal, Mapping, MpCapableHandshake, MpJoinResponder, MptcpOption, initial_data_seq,
};
use raven_tcpip::{IpAddr, MptcpSocket, Stack};
use raven_tcpip_sim::{Endpoint, Link};
use raven_tcpip_wire::checksum::ChecksumContext;
use raven_tcpip_wire::ethernet::EthernetFrame;
use raven_tcpip_wire::ipv4::Ipv4Packet;
use raven_tcpip_wire::tcp::{TcpFlags, TcpPacket};
use std::{cell::RefCell, rc::Rc};

const LOCAL: u64 = 0x0102030405060708;
const PEER: u64 = 0x1122334455667788;
struct Peer {
    link: Link,
    stack: Rc<RefCell<Stack<Endpoint>>>,
    port: u16,
    seq: u32,
    ack: u32,
}

impl Peer {
    fn new() -> Self {
        let (link, stack, _) = pair();
        Self {
            link,
            stack: Rc::new(RefCell::new(stack)),
            port: 0,
            seq: 123,
            ack: 0,
        }
    }
    fn last(&mut self, expected: &[u8]) -> Option<MptcpOption> {
        let trace = self.link.trace();
        let frame = EthernetFrame::parse(&trace.entries().last().unwrap().bytes).unwrap();
        let ip = Ipv4Packet::parse(frame.payload()).unwrap();
        let tcp =
            TcpPacket::parse(ip.payload(), ChecksumContext::ipv4(ip.src(), ip.dst())).unwrap();
        self.port = tcp.src_port();
        self.ack = tcp
            .sequence()
            .wrapping_add(u32::from(tcp.flags().syn()) + tcp.payload_len() as u32);
        assert_eq!(tcp.payload(), expected);
        raven_mptcp::option::parse_options(&tcp.as_bytes()[20..tcp.header_len()])
            .unwrap()
            .pop()
    }
    fn reply(&mut self, syn: bool, option: Option<MptcpOption>, data: &[u8]) {
        let flags = if syn {
            TcpFlags::from_bits(TcpFlags::SYN.bits() | TcpFlags::ACK.bits())
        } else {
            TcpFlags::ACK
        };
        let mut options = option.map_or_else(Vec::new, |o| o.to_vec());
        if syn {
            options.extend_from_slice(&[4, 2]);
        }
        inject_segment_with_options(
            &mut self.stack.borrow_mut(),
            B,
            A,
            80,
            self.port,
            self.seq,
            self.ack,
            flags,
            data,
            &options,
        );
        self.seq = self.seq.wrapping_add(u32::from(syn) + data.len() as u32);
    }
    fn connect(&mut self) -> MptcpSocket<Endpoint> {
        self.negotiate(false)
    }
    fn negotiate(&mut self, checksum: bool) -> MptcpSocket<Endpoint> {
        let mut socket =
            MptcpSocket::connect(self.stack.clone(), (IpAddr::V4(address(B)), 80), LOCAL).unwrap();
        assert!(socket.subflows().is_empty());
        let mut remote = MpCapableHandshake::responder(PEER, checksum);
        let synack = remote.accept_syn(&self.last(&[]).unwrap()).unwrap();
        self.reply(true, Some(synack), &[]);
        remote.accept_ack(&self.last(&[]).unwrap()).unwrap();
        socket.service().unwrap();
        assert_eq!(socket.subflows().len(), 1);
        socket
    }
}

fn dss(dsn: u64, len: u16, ack: u64) -> MptcpOption {
    MptcpOption::Dss(DataSequenceSignal {
        data_ack: Some(initial_data_seq(LOCAL).wrapping_add(1 + ack)),
        ack_64: true,
        mapping: Some(Mapping {
            data_seq: initial_data_seq(PEER).wrapping_add(1 + dsn),
            subflow_seq: 1,
            data_len: len,
            checksum: None,
            dsn_64: true,
        }),
        data_fin: false,
    })
}

#[test]
fn restored_subflow_reports_holes_within_the_dss_option_budget() {
    let mut peer = Peer::new();
    let stream = peer.connect();
    let first = peer.seq;
    let start = peer.link.trace().entries().len();
    for offset in [2, 4, 6, 8] {
        peer.seq = first.wrapping_add(offset);
        peer.reply(false, Some(dss(0, 10, 0)), b"x");
        assert!(matches!(peer.last(&[]), Some(MptcpOption::Dss(_))));
    }
    assert_eq!(common::trace_sack_blocks(&peer.link, start), [1, 2, 3, 3]);
    assert!(!stream.readiness().readable);
}

#[test]
fn both_ends_negotiate_sack_on_joined_paths() {
    let Joined {
        c,
        d,
        mut client,
        mut server,
        ..
    } = joined(true);
    for (stack, socket) in [(c, &mut client), (d, &mut server)] {
        socket.service().unwrap();
        let fd = socket.transport_id(1).unwrap();
        assert_eq!(stack.borrow().test_tcp_sack_permitted(fd), Some(true));
    }
}

#[test]
fn reordered_tail_must_pass_the_mapping_checksum_before_delivery() {
    let mut peer = Peer::new();
    let mut stream = peer.negotiate(true);
    let mut mapping = dss(0, 6, 0);
    if let MptcpOption::Dss(signal) = &mut mapping {
        let m = signal.mapping.as_mut().unwrap();
        m.checksum = Some(raven_mptcp::dss::checksum(m.data_seq, 1, 6, b"abcdef"));
    }
    let first = peer.seq;
    peer.seq += 3;
    peer.reply(false, None, b"bad");
    peer.seq = first;
    peer.reply(false, Some(mapping), b"abc");
    let mut buf = [0; 6];
    assert_eq!(stream.recv(&mut buf), Err(raven_abi::errno::Errno::EAGAIN));
    peer.reply(false, None, b"def");
    assert_eq!(stream.recv(&mut buf), Ok(6));
    assert_eq!(&buf, b"abcdef");
}

#[test]
fn restored_subflow_drains_split_dss_tail_without_waiting_for_another_timeout() {
    let mut peer = Peer::new();
    let mut stream = peer.connect();
    let first = peer.seq;
    let mapping = dss(0, 9, 0);
    for (offset, bytes) in [(6, b"ghi"), (3, b"def"), (3, b"def")] {
        peer.seq = first.wrapping_add(offset);
        peer.reply(false, Some(mapping.clone()), bytes);
        stream.service().unwrap();
        assert!(!stream.readiness().readable);
    }
    peer.seq = first;
    peer.reply(false, Some(mapping), b"abc");
    let mut buf = [0; 9];
    assert_eq!(stream.recv(&mut buf), Ok(9));
    assert_eq!(&buf, b"abcdefghi");
    assert!(!stream.readiness().readable);
}

#[test]
fn full_segment_burst_shares_tcp_and_data_acks_without_spending_each_tx_slot() {
    let mut peer = Peer::new();
    let mut stream = peer.connect();
    let start = peer.link.trace().entries().len();
    let mapping = dss(0, 2048, 0);
    for _ in 0..4 {
        peer.reply(false, Some(mapping.clone()), &[0x5a; 512]);
    }
    stream.service().unwrap();
    let acks = common::trace_link_tcp(&peer.link, start);
    assert_eq!(acks.last().unwrap().2, peer.seq);
    assert!(acks.len() <= 3, "{} ACKs for four segments", acks.len());
    let count = acks.len();
    peer.stack
        .borrow_mut()
        .poll(raven_tcpip::Instant::from_millis(100));
    assert_eq!(common::trace_link_tcp(&peer.link, start).len(), count);
}

#[test]
fn restored_subflow_accepts_in_window_ack_ahead_of_missing_reverse_data() {
    let mut peer = Peer::new();
    let mut stream = peer.connect();
    let fd = stream.transport_id(0).unwrap();
    let stack = peer.stack.clone();
    let queued = || stack.borrow().socket_info(fd).unwrap().send_queue;
    assert_eq!(stream.send(b"restored"), Ok(8));
    peer.last(b"restored");
    let next = peer.seq;
    let ack = MptcpOption::Dss(DataSequenceSignal {
        mapping: None,
        data_ack: Some(initial_data_seq(LOCAL).wrapping_add(9)),
        ack_64: true,
        data_fin: false,
    });
    // The peer sent data while this link was disconnected. It now ACKs
    // our new bytes before retransmitting the hole in the other direction.
    for offset in [u32::MAX - 1, 65535] {
        peer.seq = next.wrapping_add(offset);
        peer.reply(false, Some(ack.clone()), &[]);
        stream.service().unwrap();
        assert_eq!(queued(), 8);
        assert_eq!(stream.subflows()[0].bytes_in_flight, 8);
    }
    peer.seq = next.wrapping_add(16384);
    let MptcpOption::Dss(mut fin) = dss(0, 1, 8) else {
        unreachable!()
    };
    fin.data_fin = true;
    fin.mapping.as_mut().unwrap().subflow_seq = 0;
    peer.reply(false, Some(MptcpOption::Dss(fin)), &[]);
    stream.service().unwrap();
    assert!(!stream.readiness().hup);
    assert_eq!(queued(), 8);
    peer.reply(false, Some(dss(16384, 1, 8)), b"x");
    stream.service().unwrap();
    assert_eq!(queued(), 8);
    assert!(!stream.readiness().readable);
    peer.reply(false, Some(ack), &[]);
    stream.service().unwrap();
    assert_eq!(queued(), 0);
    assert_eq!(stream.subflows()[0].bytes_in_flight, 0);
    peer.seq = next;
    peer.reply(false, Some(dss(0, 3, 8)), b"abc");
    let mut data = [0; 3];
    assert_eq!(stream.recv(&mut data), Ok(3));
    assert_eq!(&data, b"abc");
}

#[test]
fn live_path_mtu_update_preserves_negotiated_dss_space() {
    let mut peer = Peer::new();
    let client = peer.connect();
    let fd = client.transport_id(0).unwrap();
    let mut stack = peer.stack.borrow_mut();
    let before = stack.socket_info(fd).unwrap().mss;
    common::inject_icmp_frag_needed(&mut stack, A, B, 600);
    assert_eq!(
        stack.socket_info(fd).unwrap().mss,
        before.min(600 - 40 - 32)
    );
}

type Host = Rc<RefCell<Stack<Endpoint>>>;

struct Joined {
    primary: Link,
    link: Link,
    c: Host,
    d: Host,
    other: raven_tcpip::SocketId,
    client: MptcpSocket<Endpoint>,
    server: MptcpSocket<Endpoint>,
}

fn joined(backup: bool) -> Joined {
    let (wired, a, b) = pair();
    let (link, c, d) = pair();
    let (a, b) = (Rc::new(RefCell::new(a)), Rc::new(RefCell::new(b)));
    let (c, d) = (Rc::new(RefCell::new(c)), Rc::new(RefCell::new(d)));
    let listen = |stack: &Host| {
        let mut stack = stack.borrow_mut();
        let fd = stack.tcp_listen(80, 8).unwrap();
        stack.enable_mptcp_listener(fd, || Ok(PEER)).unwrap();
        fd
    };
    let (primary, alternate) = (listen(&b), listen(&d));
    let remote = (IpAddr::V4(address(B)), 80);
    let mut client = MptcpSocket::connect(a.clone(), remote, LOCAL).unwrap();
    common::pump(&mut a.borrow_mut(), &mut b.borrow_mut(), 0, 50);
    client.service().unwrap();
    let accepted = b.borrow_mut().tcp_accept(primary).unwrap().unwrap();
    let mut server = MptcpSocket::accepted(b.clone(), accepted).unwrap().unwrap();
    server.allow_join(d.clone(), alternate, 1).unwrap();
    client.join(c.clone(), remote, 1, 7, backup).unwrap();
    common::pump(&mut c.borrow_mut(), &mut d.borrow_mut(), 0, 60);
    Joined {
        primary: wired,
        link,
        c,
        d,
        other: alternate,
        client,
        server,
    }
}

#[test]
fn carrier_loss_defers_data_ack_on_the_unavailable_subflow_until_recovery() {
    let Joined {
        primary,
        c,
        d,
        mut client,
        mut server,
        ..
    } = joined(true);
    for socket in [&mut client, &mut server] {
        socket.service().unwrap();
        socket.set_path_available(0, false).unwrap();
    }
    let start = primary.trace().entries().len();
    for n in 0..12 {
        assert_eq!(client.send(&[n]), Ok(1));
        common::pump(
            &mut c.borrow_mut(),
            &mut d.borrow_mut(),
            300 + 300 * n as i64,
            50,
        );
        let mut buf = [0];
        assert_eq!(server.recv(&mut buf), Ok(1));
        assert_eq!(buf, [n]);
    }
    assert_eq!(common::trace_link_tcp(&primary, start).len(), 0);
    server.set_path_available(0, true).unwrap();
    server.service().unwrap();
    server.service().unwrap();
    assert_eq!(common::trace_link_tcp(&primary, start).len(), 1);
}

#[test]
fn joined_paths_keep_dss_space_when_probing_the_interface_mtu() {
    let Joined {
        link,
        c,
        d,
        mut client,
        mut server,
        ..
    } = joined(false);
    let start = link.trace().entries().len();
    for socket in [&mut client, &mut server] {
        socket.service().unwrap();
        socket.set_path_available(0, false).unwrap();
        assert_eq!(socket.active(), Some(1));
        assert_eq!(socket.send(&[0x55; 4096]), Ok(4096));
    }
    // Both endpoints already negotiated the full interface MSS. There
    // is no room to probe above the payload ceiling after reserving DSS.
    assert_eq!(
        (
            c.borrow().counters().plpmtud_probes,
            d.borrow().counters().plpmtud_probes
        ),
        (0, 0)
    );
    common::pump(&mut c.borrow_mut(), &mut d.borrow_mut(), 100, 100);
    // One 4 KiB write fits in three frames on a standard Ethernet path.
    // Avoid another descriptor for a short tail at each mapping boundary.
    let sizes: Vec<_> = link.trace().entries()[start..]
        .iter()
        .filter_map(|entry| {
            let frame = EthernetFrame::parse(&entry.bytes).unwrap();
            let ip = Ipv4Packet::parse(frame.payload()).unwrap();
            let tcp =
                TcpPacket::parse(ip.payload(), ChecksumContext::ipv4(ip.src(), ip.dst())).unwrap();
            (tcp.payload_len() != 0).then_some(tcp.payload_len())
        })
        .collect();
    assert_eq!(sizes.len(), 6, "{sizes:?}");
    for socket in [&mut client, &mut server] {
        let mut buf = [0; 4096];
        assert_eq!(socket.recv(&mut buf), Ok(4096));
        assert_eq!(buf, [0x55; 4096]);
    }
}

#[test]
fn only_authenticated_peer_addresses_are_echoed_and_used() {
    let mut peer = Peer::new();
    let mut stream = peer.connect();
    let ip = [192, 0, 2, 17];
    let address = raven_mptcp::Address::V4(ip);
    let signal = |hmac| MptcpOption::AddAddr {
        echo: false,
        address_id: 7,
        address,
        port: None,
        hmac: Some(hmac),
    };
    let start = peer.link.trace().entries().len();
    peer.reply(false, Some(signal([0; 8])), &[]);
    stream.service().unwrap();
    assert_eq!(stream.peer_endpoint(|_| true), None);
    assert_eq!(peer.link.trace().entries().len(), start);
    for _ in 0..2 {
        let tag = [0xd1, 0x84, 0x83, 0xf6, 0x65, 0x6a, 0x24, 0xfb];
        peer.reply(false, Some(signal(tag)), &[]);
        stream.service().unwrap();
        assert_eq!(stream.peer_endpoint(|_| true), Some((ip, None)));
        assert_eq!(
            peer.last(&[]),
            Some(MptcpOption::AddAddr {
                echo: true,
                address_id: 7,
                address,
                port: None,
                hmac: None,
            })
        );
    }
    assert_eq!(peer.link.trace().entries().len(), start + 2);
    let remove = MptcpOption::RemoveAddr(raven_mptcp::RemoveIds { ids: vec![7] });
    peer.reply(false, Some(remove), &[]);
    stream.service().unwrap();
    assert_eq!(stream.peer_endpoint(|_| true), None);
}

#[test]
fn passive_address_signal_requires_live_registration_and_matching_echo() {
    use raven_mptcp::Address;
    use raven_tcpip::{Instant, Ipv4Config};

    let (link, a, b) = pair();
    let (_, _, mut d) = pair();
    let alternate = [192, 0, 2, 17];
    let lease = |ip| Ipv4Config {
        addr: address(ip),
        prefix_len: 24,
        gateway: None,
    };
    d.set_ipv4(lease(alternate)).unwrap();
    let (a, b, d) = (
        Rc::new(RefCell::new(a)),
        Rc::new(RefCell::new(b)),
        Rc::new(RefCell::new(d)),
    );
    let listen = |stack: &Host| {
        let mut stack = stack.borrow_mut();
        let fd = stack.tcp_listen(80, 8).unwrap();
        stack.enable_mptcp_listener(fd, || Ok(PEER)).unwrap();
        fd
    };
    let (primary, other) = (listen(&b), listen(&d));
    let mut client = MptcpSocket::connect(a.clone(), (IpAddr::V4(address(B)), 80), LOCAL).unwrap();
    common::pump(&mut a.borrow_mut(), &mut b.borrow_mut(), 0, 50);
    client.service().unwrap();
    let accepted = b.borrow_mut().tcp_accept(primary).unwrap().unwrap();
    let mut server = MptcpSocket::accepted(b.clone(), accepted).unwrap().unwrap();
    let start = link.trace().entries().len();
    assert!(server.announce_join(7).is_err());
    assert_eq!(link.trace().entries().len(), start);
    server.allow_join(d.clone(), other, 7).unwrap();
    server.announce_join(7).unwrap();
    server.announce_join(7).unwrap();
    assert_eq!(link.trace().entries().len(), start + 1);
    let trace = link.trace();
    let frame = EthernetFrame::parse(&trace.entries()[start].bytes).unwrap();
    let ip = Ipv4Packet::parse(frame.payload()).unwrap();
    let tcp = TcpPacket::parse(ip.payload(), ChecksumContext::ipv4(ip.src(), ip.dst())).unwrap();
    assert_eq!(tcp.flags(), TcpFlags::ACK);
    assert!(tcp.payload().is_empty());
    let options =
        raven_mptcp::option::parse_options(&tcp.as_bytes()[20..tcp.header_len()]).unwrap();
    assert_eq!(
        options,
        [MptcpOption::AddAddr {
            echo: false,
            address_id: 7,
            address: Address::V4(alternate),
            port: None,
            // Independent HMAC-SHA256(PEER || LOCAL, ID || IPv4 || zero port), low 64 bits.
            hmac: Some([0xd1, 0x84, 0x83, 0xf6, 0x65, 0x6a, 0x24, 0xfb]),
        }]
    );
    let echo = |ip| {
        let option = MptcpOption::AddAddr {
            echo: true,
            address_id: 7,
            address: Address::V4(ip),
            port: None,
            hmac: None,
        };
        common::inject_segment_with_options(
            &mut b.borrow_mut(),
            A,
            B,
            tcp.dst_port(),
            tcp.src_port(),
            tcp.acknowledgement(),
            tcp.sequence(),
            TcpFlags::ACK,
            &[],
            &option.to_vec(),
        );
    };
    echo(B);
    b.borrow_mut().poll(Instant::from_millis(5000));
    server.announce_join(7).unwrap();
    assert_eq!(link.trace().entries().len(), start + 2);
    echo(alternate);
    b.borrow_mut().poll(Instant::from_millis(15000));
    server.announce_join(7).unwrap();
    assert_eq!(link.trace().entries().len(), start + 2);
    // A replacement lease must not reuse the ID until withdrawal made
    // it onto the wire. Refuse the first transmission at the device.
    let replacement = [192, 0, 2, 19];
    d.borrow_mut().set_ipv4(lease(replacement)).unwrap();
    let config = link.config();
    link.set_config(raven_tcpip_sim::LinkConfig { mtu: 40, ..config });
    assert!(server.announce_join(7).is_err());
    link.set_config(config);
    b.borrow_mut().poll(Instant::from_millis(20000));
    server.announce_join(7).unwrap();
    server.announce_join(7).unwrap();
    let trace = link.trace();
    let signals: Vec<_> = trace.entries()[start + 2..]
        .iter()
        .flat_map(|entry| {
            let frame = EthernetFrame::parse(&entry.bytes).unwrap();
            let ip = Ipv4Packet::parse(frame.payload()).unwrap();
            let tcp =
                TcpPacket::parse(ip.payload(), ChecksumContext::ipv4(ip.src(), ip.dst())).unwrap();
            raven_mptcp::option::parse_options(&tcp.as_bytes()[20..tcp.header_len()]).unwrap()
        })
        .collect();
    assert!(matches!(
        signals.as_slice(),
        [
            MptcpOption::RemoveAddr(old),
            MptcpOption::AddAddr { address_id: 7, address: Address::V4(ip), .. },
        ] if old.ids == [7] && *ip == replacement
    ));
    for now in [25000, 30000, 35000, 40000, 45000] {
        b.borrow_mut().poll(Instant::from_millis(now));
        server.announce_join(7).unwrap();
    }
    // Exactly three additional transmissions without an echo.
    assert_eq!(link.trace().entries().len(), start + 7);
    d.borrow_mut().close(other).unwrap();
    assert!(server.announce_join(7).is_err());
}

#[test]
fn passive_join_is_authenticated_and_never_accepted_as_another_stream() {
    let Joined {
        c,
        d,
        other,
        mut client,
        mut server,
        ..
    } = joined(true);
    let remote = (IpAddr::V4(address(B)), 80);
    let pump = |start| common::pump(&mut c.borrow_mut(), &mut d.borrow_mut(), start, 60);
    assert_eq!(d.borrow_mut().tcp_accept(other).unwrap(), None);
    server.service().unwrap();
    client.service().unwrap();
    assert_eq!(server.subflows().len(), 2);
    assert_eq!(client.subflows().len(), 2);
    client.set_path_available(0, false).unwrap();
    server.set_path_available(0, false).unwrap();
    assert_eq!(client.send(b"wifi"), Ok(4));
    pump(300);
    let mut buf = [0; 4];
    assert_eq!(server.recv(&mut buf), Ok(4));
    assert_eq!(&buf, b"wifi");
    assert_eq!(server.send(b"pong"), Ok(4));
    pump(600);
    assert_eq!(client.recv(&mut buf), Ok(4));
    assert_eq!(&buf, b"pong");
    server.close().unwrap();
    client.remove_path(1).unwrap();
    client.join(c.clone(), remote, 1, 8, true).unwrap();
    pump(900);
    client.service().unwrap();
    assert_eq!(client.subflows().len(), 1);
    assert_eq!(d.borrow_mut().tcp_accept(other).unwrap(), None);
}

#[test]
fn passive_listener_negotiates_dss_and_accepts_plain_tcp_separately() {
    let (_, a, b) = pair();
    let (a, b) = (Rc::new(RefCell::new(a)), Rc::new(RefCell::new(b)));
    let listener = b.borrow_mut().tcp_listen(80, 8).unwrap();
    b.borrow_mut()
        .enable_mptcp_listener(listener, || Ok(PEER))
        .unwrap();
    let remote = (IpAddr::V4(address(B)), 80);
    let mut client = MptcpSocket::connect(a.clone(), remote, LOCAL).unwrap();
    let pump = |start| common::pump(&mut a.borrow_mut(), &mut b.borrow_mut(), start, 40);
    pump(0);
    client.service().unwrap();
    assert!(!client.is_fallback());
    let accepted = b.borrow_mut().tcp_accept(listener).unwrap().unwrap();
    let mut server = MptcpSocket::accepted(b.clone(), accepted).unwrap().unwrap();
    assert_eq!(client.send(b"hello"), Ok(5));
    pump(200);
    let mut buf = [0; 5];
    assert_eq!(server.recv(&mut buf), Ok(5));
    assert_eq!(&buf, b"hello");
    assert_eq!(server.send(b"world"), Ok(5));
    pump(400);
    assert_eq!(client.recv(&mut buf), Ok(5));
    assert_eq!(&buf, b"world");
    a.borrow_mut().tcp_connect(remote, None).unwrap();
    pump(600);
    let plain = b.borrow_mut().tcp_accept(listener).unwrap().unwrap();
    assert!(MptcpSocket::accepted(b.clone(), plain).unwrap().is_none());
}

#[test]
fn retired_primary_can_rejoin_without_replacing_the_meta_socket() {
    let mut eth = Peer::new();
    let mut wlan = Peer::new();
    let mut socket = eth.connect();
    let remote = (IpAddr::V4(address(B)), 80);
    for (peer, id) in [(&mut wlan, 1), (&mut eth, 0)] {
        if id == 0 {
            let old = socket.transport_id(0).unwrap();
            peer.stack.borrow_mut().abort(old).unwrap();
            socket.service().unwrap();
        }
        socket
            .join(peer.stack.clone(), remote, id, 7 + u32::from(id), id == 1)
            .unwrap();
        let mut responder = MpJoinResponder::new(LOCAL, PEER, 17 + u32::from(id), 2, id == 1);
        let synack = responder.accept_syn(&peer.last(&[]).unwrap()).unwrap();
        peer.reply(true, Some(synack), &[]);
        responder.accept_ack(&peer.last(&[]).unwrap()).unwrap();
        peer.reply(false, None, &[]);
        socket.service().unwrap();
    }
    assert_eq!(socket.active(), Some(0));
    assert_eq!(socket.send(b"back"), Ok(4));
    eth.last(b"back").unwrap();
}

#[test]
fn primary_reset_reinjects_and_releases_both_dead_transports() {
    let mut eth = Peer::new();
    let mut wlan = Peer::new();
    let mut socket = eth.connect();
    let remote = (IpAddr::V4(address(B)), 80);
    socket.join(wlan.stack.clone(), remote, 1, 7, true).unwrap();
    let mut responder = MpJoinResponder::new(LOCAL, PEER, 17, 2, true);
    let synack = responder.accept_syn(&wlan.last(&[]).unwrap()).unwrap();
    wlan.reply(true, Some(synack), &[]);
    responder.accept_ack(&wlan.last(&[]).unwrap()).unwrap();
    wlan.reply(false, None, &[]);
    socket.service().unwrap();
    assert_eq!(socket.send(b"once"), Ok(4));
    let mapping = eth.last(b"once");
    let primary = socket.transport_id(0).unwrap();
    eth.stack.borrow_mut().abort(primary).unwrap();
    socket.service().unwrap();
    assert_eq!(socket.transport_id(0), None);
    assert_eq!(socket.subflows().len(), 1);
    assert_eq!(socket.active(), Some(1));
    assert_eq!(wlan.last(b"once"), mapping);
    let backup = socket.transport_id(1).unwrap();
    wlan.stack.borrow_mut().abort(backup).unwrap();
    assert_eq!(socket.service(), Err(raven_abi::errno::Errno::ECONNRESET));
    assert!(socket.subflows().is_empty());
    assert!(socket.readiness().error && socket.readiness().hup);
    assert!(!socket.readiness().writable);
    assert_eq!(
        socket.recv(&mut [0; 8]),
        Err(raven_abi::errno::Errno::ECONNRESET)
    );
    socket.close().unwrap();
}

#[test]
fn join_ack_loss_retries_then_releases_the_alternate_for_rejoin() {
    let mut eth = Peer::new();
    let mut wlan = Peer::new();
    let mut socket = eth.connect();
    let remote = (IpAddr::V4(address(B)), 80);
    socket.join(wlan.stack.clone(), remote, 1, 7, true).unwrap();
    let mut responder = MpJoinResponder::new(LOCAL, PEER, 17, 2, true);
    let synack = responder.accept_syn(&wlan.last(&[]).unwrap()).unwrap();
    wlan.reply(true, Some(synack), &[]);
    let third = wlan.last(&[]).unwrap();
    let before = wlan.link.trace().entries().len();
    for now in [1000, 3000, 7000, 15000, 31000] {
        wlan.stack
            .borrow_mut()
            .poll(raven_tcpip::Instant::from_millis(now));
        socket.service().unwrap();
        if now == 1000 {
            assert_eq!(wlan.link.trace().entries().len(), before + 1);
            assert_eq!(wlan.last(&[]), Some(third.clone()));
        }
    }
    assert_eq!(socket.subflows().len(), 1);
    assert_eq!(socket.transport_id(1), None);
    socket.join(wlan.stack.clone(), remote, 1, 8, true).unwrap();
    assert_eq!(socket.send(b"primary"), Ok(7));
}

#[test]
fn data_fin_retries_until_data_ack() {
    let mut eth = Peer::new();
    let mut socket = eth.connect();
    socket.shutdown_write().unwrap();
    let first = eth.last(&[]).unwrap();
    let before = eth.link.trace().entries().len();
    eth.stack
        .borrow_mut()
        .poll(raven_tcpip::Instant::from_millis(1000));
    socket.service().unwrap();
    assert_eq!(eth.link.trace().entries().len(), before + 1);
    assert_eq!(eth.last(&[]), Some(first));
    eth.reply(
        false,
        Some(MptcpOption::Dss(DataSequenceSignal {
            mapping: None,
            data_ack: Some(initial_data_seq(LOCAL).wrapping_add(2)),
            ack_64: true,
            data_fin: false,
        })),
        &[],
    );
    socket.service().unwrap();
    let after = eth.link.trace().entries().len();
    eth.stack
        .borrow_mut()
        .poll(raven_tcpip::Instant::from_millis(4000));
    socket.service().unwrap();
    assert_eq!(eth.link.trace().entries().len(), after);
}

#[test]
fn negotiated_join_reinjects_and_reorders_on_two_stacks() {
    let mut eth = Peer::new();
    let mut wlan = Peer::new();
    let mut socket = eth.connect();
    let first = socket.subflows()[0].subflow_id;
    socket
        .join(
            wlan.stack.clone(),
            (IpAddr::V4(address(B)), 80),
            1,
            0x11223344,
            true,
        )
        .unwrap();
    let mut remote = MpJoinResponder::new(LOCAL, PEER, 0x55667788, 2, true);
    let synack = remote.accept_syn(&wlan.last(&[]).unwrap()).unwrap();
    wlan.reply(true, Some(synack), &[]);
    remote.accept_ack(&wlan.last(&[]).unwrap()).unwrap();
    assert_eq!(socket.subflows().len(), 1);
    wlan.reply(false, None, &[]);
    socket.service().unwrap();
    assert_eq!(socket.subflows().len(), 2);
    assert_eq!(socket.send(b"abc"), Ok(3));
    let sent = eth.last(b"abc").unwrap();
    socket.set_path_available(first, false).unwrap();
    socket.service().unwrap();
    assert_eq!(wlan.last(b"abc"), Some(sent.clone()));
    assert!(
        matches!(sent,MptcpOption::Dss(DataSequenceSignal{mapping:Some(Mapping{data_seq,subflow_seq:1,data_len:3,..}),..}) if data_seq==initial_data_seq(LOCAL).wrapping_add(1))
    );
    wlan.reply(false, Some(dss(3, 3, 3)), b"def");
    let mut bytes = [0; 6];
    assert_eq!(
        socket.recv(&mut bytes),
        Err(raven_abi::errno::Errno::EAGAIN)
    );
    socket.set_path_available(first, true).unwrap();
    eth.reply(false, Some(dss(0, 3, 3)), b"abc");
    assert_eq!(socket.recv(&mut bytes), Ok(6));
    assert_eq!(&bytes, b"abcdef");
    assert!(
        socket
            .subflows()
            .iter()
            .all(|flow| flow.bytes_in_flight == 0)
    );
    assert!(
        matches!(eth.last(&[]),Some(MptcpOption::Dss(DataSequenceSignal{data_ack:Some(ack),..})) if ack==initial_data_seq(PEER).wrapping_add(7))
    );
}

#[test]
fn split_mapping_accepts_repeated_or_omitted_dss_and_checks_the_whole_payload() {
    for checksum in [false, true] {
        let mut peer = Peer::new();
        let mut socket = peer.negotiate(checksum);
        let mut option = dss(0, 9, 0);
        if checksum && let MptcpOption::Dss(signal) = &mut option {
            let m = signal.mapping.as_mut().unwrap();
            m.checksum = Some(raven_mptcp::dss::checksum(m.data_seq, 1, 9, b"abcdefghi"));
        }
        let mut buf = [0; 9];
        peer.reply(false, Some(option.clone()), b"abc");
        peer.reply(false, Some(option), b"def");
        assert_eq!(socket.recv(&mut buf), Err(raven_abi::errno::Errno::EAGAIN));
        if checksum {
            peer.reply(false, None, b"bad");
            assert_eq!(socket.recv(&mut buf), Err(raven_abi::errno::Errno::EAGAIN));
            peer.seq -= 3;
        }
        peer.reply(false, None, b"ghi");
        assert_eq!(socket.recv(&mut buf), Ok(9));
        assert_eq!(&buf, b"abcdefghi");
    }
}

#[test]
fn negotiated_half_close_sends_a_dss_fin_and_keeps_reading() {
    let mut eth = Peer::new();
    let mut socket = eth.connect();
    socket.shutdown_write().unwrap();
    assert!(
        matches!(eth.last(&[]),Some(MptcpOption::Dss(DataSequenceSignal{data_fin:true,mapping:Some(Mapping{subflow_seq:0,data_len:1,data_seq,..}),..})) if data_seq==initial_data_seq(LOCAL).wrapping_add(1))
    );
    eth.reply(false, Some(dss(0, 3, 1)), b"abc");
    let mut buf = [0; 3];
    assert_eq!(socket.recv(&mut buf), Ok(3));
    assert_eq!(&buf, b"abc");
}

#[test]
fn ordinary_synack_falls_back_without_sending_dss() {
    let mut peer = Peer::new();
    let mut socket =
        MptcpSocket::connect(peer.stack.clone(), (IpAddr::V4(address(B)), 80), LOCAL).unwrap();
    assert!(matches!(
        peer.last(&[]),
        Some(MptcpOption::MpCapable { .. })
    ));
    peer.reply(true, None, &[]);
    socket.service().unwrap();
    assert!(socket.is_fallback() && socket.subflows().is_empty());
    assert_eq!(socket.send(b"plain"), Ok(5));
    assert_eq!(peer.last(b"plain"), None);
}

#[test]
fn plain_response_to_join_never_creates_a_second_plain_stream() {
    let mut eth = Peer::new();
    let mut wlan = Peer::new();
    let mut socket = eth.connect();
    socket
        .join(wlan.stack.clone(), (IpAddr::V4(address(B)), 80), 1, 7, true)
        .unwrap();
    wlan.last(&[]).unwrap();
    wlan.reply(true, None, &[]);
    socket.service().unwrap();
    assert_eq!(socket.subflows().len(), 1);
    assert_eq!(socket.send(b"still up"), Ok(8));
    assert!(eth.last(b"still up").is_some());
}
