// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use alloc::{collections::VecDeque, rc::Rc};
use core::cell::RefCell;
use raven_netcore::{ChecksumOffload, DeviceCaps, Instant, Medium, TxError};

const WIFI: [u8; 6] = [2, 0, 0, 0, 0, 3];
const ADDR: [u8; 4] = [192, 0, 2, 17];

#[derive(Default)]
struct Lan {
    rx: [VecDeque<Vec<u8>>; 3],
    unplugged: bool,
    isolated: bool,
    sent: [Vec<Vec<u8>>; 3],
}

struct Port(usize, Rc<RefCell<Lan>>);

impl Device for Port {
    fn capabilities(&self) -> DeviceCaps {
        DeviceCaps {
            medium: Medium::Ethernet,
            mtu: 1514,
            hardware_addr: Some([MAC, NIC_MAC, WIFI][self.0]),
            checksum_offload: ChecksumOffload::None,
        }
    }

    fn receive(&mut self, _: Instant, consume: &mut dyn FnMut(&[u8])) -> bool {
        let Some(frame) = self.1.borrow_mut().rx[self.0].pop_front() else {
            return false;
        };
        consume(&frame);
        true
    }

    fn transmit(
        &mut self,
        _: Instant,
        len: usize,
        fill: &mut dyn FnMut(&mut [u8]),
    ) -> Result<(), TxError> {
        let mut lan = self.1.borrow_mut();
        if lan.unplugged && self.0 == 1 {
            return Err(TxError::Down);
        }
        let mut frame = vec![0; len];
        fill(&mut frame);
        assert_eq!(frame[6..12], [MAC, NIC_MAC, WIFI][self.0]);
        for (i, mac) in [MAC, NIC_MAC, WIFI].into_iter().enumerate() {
            if i == self.0 || (lan.unplugged && i == 1) || (lan.isolated && (i == 2 || self.0 == 2))
            {
                continue;
            }
            if frame[..6] == mac || frame[..6] == [255; 6] {
                lan.rx[i].push_back(frame.clone());
            }
        }
        lan.sent[self.0].push(frame);
        Ok(())
    }
}

fn setup(lan: &Rc<RefCell<Lan>>) -> Netd<Loopback> {
    let policy = || {
        Some(
            crate::FilterPolicy::from_text(include_str!(
                "../../../../profiles/0.1.0-ufs.d/pf.conf"
            ))
            .unwrap(),
        )
    };
    let mut server = new_netd();
    server.attach_nic_with_filter(
        Port(1, lan.clone()),
        NicConfig::static_config(NIC_MAC, 1500, ADDR, 24, None),
        0,
        policy(),
    );
    server.attach_wlan(
        Port(2, lan.clone()),
        NicConfig::static_config(WIFI, 1500, [192, 0, 2, 18], 24, None),
        0,
        policy(),
    );
    server
}

fn announced(frames: &[Vec<u8>], mac: [u8; 6]) -> bool {
    frames.iter().any(|f| {
        f.len() >= 42
            && f[..6] == [255; 6]
            && f[12..14] == [8, 6]
            && f[20..22] == [0, 1]
            && f[22..28] == mac
            && f[28..32] == ADDR
            && f[38..42] == ADDR
    })
}

#[test]
fn overlapping_but_isolated_lans_never_transfer_the_wired_address() {
    let lan = Rc::new(RefCell::new(Lan::default()));
    lan.borrow_mut().isolated = true;
    let mut server = setup(&lan);
    for now in 0..10 {
        server.poll(now);
    }
    server.set_carrier(Interface::Nic, false);
    server.poll(10);
    assert!(!announced(&lan.borrow().sent[2], WIFI));
}

#[test]
fn announcements_repeat_on_the_current_port_and_stop_after_a_carrier_change() {
    let lan = Rc::new(RefCell::new(Lan::default()));
    let mut server = setup(&lan);
    for now in 0..10 {
        server.poll(now);
    }
    server.set_carrier(Interface::Nic, false);
    assert!(announced(&lan.borrow().sent[2], WIFI));
    lan.borrow_mut().sent = Default::default();
    server.poll(2008);
    assert!(!announced(&lan.borrow().sent[2], WIFI));
    server.poll(2009);
    assert!(announced(&lan.borrow().sent[2], WIFI));
    server.set_carrier(Interface::Nic, true);
    assert!(announced(&lan.borrow().sent[1], NIC_MAC));
    lan.borrow_mut().sent = Default::default();
    server.poll(4009);
    assert!(announced(&lan.borrow().sent[1], NIC_MAC));
    assert!(!announced(&lan.borrow().sent[2], WIFI));
    lan.borrow_mut().sent = Default::default();
    server.poll(6009);
    assert!(!announced(&lan.borrow().sent[1], NIC_MAC));
}

#[test]
fn wlan_reassociation_invalidates_the_old_lan_observation() {
    let lan = Rc::new(RefCell::new(Lan::default()));
    let mut server = setup(&lan);
    for now in 0..10 {
        server.poll(now);
    }
    server.set_carrier(Interface::Wlan, false);
    lan.borrow_mut().isolated = true;
    server.set_carrier(Interface::Wlan, true);
    server.set_carrier(Interface::Nic, false);
    server.poll(10);
    assert!(!announced(&lan.borrow().sent[2], WIFI));
}

#[test]
fn ordinary_tcp_keeps_one_socket_across_physical_port_changes() {
    exercise_ports(false);
}

#[test]
fn unacknowledged_tcp_data_survives_a_port_change_exactly_once() {
    exercise_ports(true);
}

fn exercise_ports(in_flight: bool) {
    let lan = Rc::new(RefCell::new(Lan::default()));
    let mut server = setup(&lan);
    let mut peer = NetCore::new(Port(0, lan.clone()), MAC, 0);
    peer.set_ipv4(Ipv4Addr::from_octets([192, 0, 2, 19]), 24, None);
    let listener = server.open("net:tcp/0.0.0.0:22").unwrap();
    let bind = Endpoint {
        ip: [0; 4],
        port: 22,
    };
    assert_eq!(
        call_socket(&mut server, listener, Call::Bind(bind)),
        Response::Ok
    );
    assert_eq!(
        call_socket(&mut server, listener, Call::Listen { backlog: 4 }),
        Response::Ok
    );
    let socket = peer
        .tcp_connect((Ipv4Addr::from_octets(ADDR), bind.port), None)
        .unwrap();
    let mut now = 0;
    for _ in 0..100 {
        now += 1;
        server.poll(now);
        peer.poll(now);
    }
    let id = accept(&mut server, listener, &mut now);
    let fd = server.open(&alloc::format!("net:accept/{id}")).unwrap();
    assert!(matches!(&server.files[&fd], File::Socket(s) if s.session.is_none()));
    for (stage, port) in [1, 2, 1].into_iter().enumerate() {
        lan.borrow_mut().sent = Default::default();
        let data = [stage as u8, 7];
        if in_flight && stage != 0 {
            assert_eq!(peer.send(socket, &data), Ok(2));
            now += 1;
            peer.poll(now);
            let old = 3 - port;
            assert!(!lan.borrow().rx[old].is_empty());
            lan.borrow_mut().rx[old].clear();
            assert_eq!(server.write(fd, 0, &data), Ok(2));
            server.poll(now);
            assert!(!lan.borrow().rx[0].is_empty());
            lan.borrow_mut().rx[0].clear();
        }
        lan.borrow_mut().unplugged = port == 2;
        server.set_carrier(Interface::Nic, port == 1);
        for _ in 0..10 {
            now += 1;
            server.poll(now);
            peer.poll(now);
        }
        if stage != 0 {
            assert!(announced(
                &lan.borrow().sent[port],
                [MAC, NIC_MAC, WIFI][port]
            ));
        }
        if !in_flight || stage == 0 {
            assert_eq!(peer.send(socket, &data), Ok(2));
            assert_eq!(server.write(fd, 0, &data), Ok(2));
        }
        for _ in 0..3000 {
            now += 1;
            server.poll(now);
            peer.poll(now);
        }
        let mut buf = [0; 8];
        assert_eq!(server.read(fd, 0, &mut buf), Ok(2));
        assert_eq!(buf[..2], data);
        assert_eq!(
            peer.recv(socket, &mut buf),
            Ok(2),
            "stage {stage}, transmitted lengths {:?}",
            lan.borrow().sent[port]
                .iter()
                .map(Vec::len)
                .collect::<Vec<_>>()
        );
        assert_eq!(buf[..2], data);
        assert_eq!(server.read(fd, 0, &mut buf), Err(Errno::EAGAIN));
        assert_eq!(peer.recv(socket, &mut buf), Err(Errno::EAGAIN));
        assert!(
            lan.borrow().sent[port]
                .iter()
                .any(|f| f[12..14] == [8, 0] && f[26..30] == ADDR)
        );
    }
}
