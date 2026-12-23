// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Keep the primary IPv4 TCP endpoints on their original stack when its
//! carrier fails. Like active-backup bonding with fail_over_mac=active,
//! use the transmitting port's own MAC and update peers by ARP announcement.
//! Both ports retain their own DHCP client, PF policy and native address.

use crate::{FilterDevice, NicConfig};
use alloc::{boxed::Box, rc::Rc, vec, vec::Vec};
use core::cell::RefCell;
use raven_netcore::{Device, DeviceCaps, Instant, Medium, TxError};
use raven_tcpip_wire::{
    arp::{ArpBuilder, ArpPacket, PACKET_LEN},
    ethernet::{EtherType, EthernetBuilder, EthernetFrame, HEADER_LEN, MacAddr},
    ipv4::{Ipv4Addr, Ipv4Packet},
};
type PhysicalPort = FilterDevice<Box<dyn Device>>;

// RFC 1122 §2.3.2.1: at most one ARP request per second per destination.
const REQUEST_INTERVAL_MS: i64 = 1000;
// RFC 5227 §2.1/2.3 and NetBSD dhcpcd arp.h: three probes, two
// announcements spaced two seconds apart.
const PROBE_NUM: u8 = 3;
const ANNOUNCE_INTERVAL_MS: i64 = 2000;
const IPPROTO_TCP: u8 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Pair {
    primary: NicConfig,
    backup: NicConfig,
}

impl Pair {
    fn eligible(primary: NicConfig, backup: NicConfig) -> Option<Self> {
        let common =
            (u32::from_be_bytes(primary.addr) ^ u32::from_be_bytes(backup.addr)).leading_zeros();
        (primary.prefix != 0
            && primary.prefix == backup.prefix
            && common >= u32::from(primary.prefix)
            && primary.addr != backup.addr
            && primary.mac != backup.mac
            && primary.mtu <= backup.mtu)
            .then_some(Self { primary, backup })
    }

    fn observes_probe(self, bytes: &[u8]) -> bool {
        let Ok(frame) = EthernetFrame::parse(bytes) else {
            return false;
        };
        if frame.ether_type() != EtherType::Arp
            || !frame.destination().is_broadcast()
            || frame.source().octets() != self.backup.mac
        {
            return false;
        }
        ArpPacket::parse(frame.payload()).is_ok_and(|arp| {
            arp.operation() == 1
                && arp.sender_hardware() == frame.source()
                && arp.sender_protocol().octets() == self.backup.addr
                && arp.target_protocol().octets() == self.primary.addr
        })
    }
}

fn request(
    port: &mut dyn Device,
    now: Instant,
    mac: [u8; 6],
    source: [u8; 4],
    target: [u8; 4],
) -> Result<(), TxError> {
    let mut buf = [0; HEADER_LEN + PACKET_LEN];
    let mut frame = EthernetBuilder::new(
        &mut buf,
        MacAddr::BROADCAST,
        mac.into(),
        EtherType::Arp,
        PACKET_LEN,
    )
    .map_err(|_| TxError::TooLong)?;
    ArpBuilder::new(
        frame.payload_mut(),
        1,
        mac.into(),
        Ipv4Addr::new(source),
        MacAddr::default(),
        Ipv4Addr::new(target),
    )
    .map_err(|_| TxError::TooLong)?
    .finish();
    port.transmit(now, buf.len(), &mut |out| out.copy_from_slice(&buf))
}

#[derive(Default)]
struct Links {
    primary: Option<PhysicalPort>,
    backup: Option<PhysicalPort>,
    pair: Option<Pair>,
    probe_at: Option<i64>,
    probes: u8,
    repeat_at: Option<i64>,
    verified: bool,
    active: bool,
    restore: Option<NicConfig>,
    // At most one receive batch. Stop pulling from the backup until the
    // original stack consumes it, even on devices with batched callbacks.
    pending: Vec<Vec<u8>>,
}

#[derive(Default)]
pub(crate) struct Continuity(Rc<RefCell<Links>>);

impl Continuity {
    pub(crate) fn attach(&self, device: PhysicalPort, primary: bool) -> impl Device + 'static {
        let mut links = self.0.borrow_mut();
        let caps = device.capabilities();
        let slot = if primary {
            &mut links.primary
        } else {
            &mut links.backup
        };
        *slot = Some(device);
        links.reset();
        Port {
            links: self.0.clone(),
            primary,
            caps,
        }
    }

    pub(crate) fn pending(&self) -> bool {
        !self.0.borrow().pending.is_empty()
    }

    pub(crate) fn update(
        &self,
        now: i64,
        primary: Option<NicConfig>,
        backup: Option<NicConfig>,
        up: bool,
    ) {
        let mut links = self.0.borrow_mut();
        let pair = primary.zip(backup).and_then(|(p, b)| Pair::eligible(p, b));
        if links.pair != pair {
            links.reset();
            links.pair = pair;
        }
        let time = Instant::from_millis(now);
        if links.repeat_at.is_some_and(|due| now >= due) && links.active != up {
            let result = if links.active {
                pair.zip(links.backup.as_mut()).map(|(p, port)| {
                    request(port, time, p.backup.mac, p.primary.addr, p.primary.addr)
                })
            } else {
                primary
                    .zip(links.primary.as_mut())
                    .map(|(p, port)| request(port, time, p.mac, p.addr, p.addr))
            };
            if result != Some(Err(TxError::Busy)) {
                links.repeat_at = None;
            }
        }
        if up
            && let Some(old) = links.restore
        {
            if primary != Some(old) {
                links.restore = None;
                links.active = false;
            } else {
                // Keep using the backup until the primary has actually sent
                // its announcement and reclaimed the TCP states.
                let Links {
                    primary: wired,
                    backup: wireless,
                    active,
                    restore,
                    repeat_at,
                    ..
                } = &mut *links;
                if let Some(port) = wired
                    && request(port, time, old.mac, old.addr, old.addr).is_ok()
                {
                    if let Some(other) = wireless {
                        port.move_tcp_address(other, old.addr, time);
                    }
                    *active = false;
                    *restore = None;
                    *repeat_at = Some(now.saturating_add(ANNOUNCE_INTERVAL_MS));
                }
            }
        }
        let Some(pair) = pair else { return };
        let Some((p, b)) = links.primary.as_ref().zip(links.backup.as_ref()) else {
            return;
        };
        let (pc, bc) = (p.capabilities(), b.capabilities());
        if pc.medium != Medium::Ethernet
            || bc.medium != Medium::Ethernet
            || pc.mtu > bc.mtu
            || pc.checksum_offload != bc.checksum_offload
        {
            return;
        }
        if up
            && !links.verified
            && links.probes < PROBE_NUM
            && links
                .probe_at
                .is_none_or(|t| now.saturating_sub(t) >= REQUEST_INTERVAL_MS)
        {
            if let Some(port) = &mut links.backup {
                match request(
                    port,
                    time,
                    pair.backup.mac,
                    pair.backup.addr,
                    pair.primary.addr,
                ) {
                    Ok(()) | Err(TxError::Down | TxError::TooLong) => {
                        links.probe_at = Some(now);
                        links.probes += 1;
                    }
                    Err(TxError::Busy) => {}
                }
            }
        } else if !up && links.verified && !links.active {
            let ip = pair.primary.addr;
            let Links {
                primary: wired,
                backup: wireless,
                ..
            } = &mut *links;
            if let (Some(port), Some(other)) = (wireless, wired)
                && request(port, time, pair.backup.mac, ip, ip).is_ok()
            {
                port.move_tcp_address(other, ip, time);
                links.active = true;
                links.restore = Some(pair.primary);
                links.repeat_at = Some(now.saturating_add(ANNOUNCE_INTERVAL_MS));
            }
        }
    }
}

impl Links {
    fn reset(&mut self) {
        self.pair = None;
        self.probe_at = None;
        self.probes = 0;
        self.repeat_at = None;
        self.verified = false;
        self.active = false;
        self.pending.clear();
    }
}

struct Port {
    links: Rc<RefCell<Links>>,
    primary: bool,
    caps: DeviceCaps,
}

// DHCP and other port-local traffic must not migrate with the TCP address.
fn belongs(frame: EthernetFrame<'_>, address: [u8; 4], outgoing: bool) -> bool {
    match frame.ether_type() {
        EtherType::Arp => ArpPacket::parse(frame.payload()).is_ok_and(|arp| {
            let ip = if outgoing {
                arp.sender_protocol()
            } else {
                arp.target_protocol()
            };
            ip.octets() == address
        }),
        EtherType::Ipv4 => Ipv4Packet::parse(frame.payload()).is_ok_and(|ip| {
            let endpoint = if outgoing { ip.src() } else { ip.dst() };
            ip.protocol() == IPPROTO_TCP && endpoint.octets() == address
        }),
        _ => false,
    }
}

impl Device for Port {
    fn capabilities(&self) -> DeviceCaps {
        self.caps
    }

    fn receive(&mut self, now: Instant, consume: &mut dyn FnMut(&[u8])) -> bool {
        let mut links = self.links.borrow_mut();
        let Links {
            primary,
            backup,
            pair,
            verified,
            active,
            pending,
            probe_at,
            ..
        } = &mut *links;
        if self.primary {
            if !pending.is_empty() {
                for bytes in pending.drain(..) {
                    consume(&bytes);
                }
                return true;
            }
            let Some(port) = primary else { return false };
            return port.receive(now, &mut |bytes| {
                if !*verified && probe_at.is_some() && pair.is_some_and(|p| p.observes_probe(bytes))
                {
                    *verified = true;
                }
                if !*active {
                    consume(bytes);
                }
            });
        }
        let Some(port) = backup else { return false };
        if !pending.is_empty() {
            return false;
        }
        port.receive(now, &mut |bytes| {
            if *active
                && let Some(p) = pair
                && let Ok(frame) = EthernetFrame::parse(bytes)
                && belongs(frame, p.primary.addr, false)
            {
                pending.push(bytes.to_vec());
            } else {
                consume(bytes);
            }
        })
    }

    fn transmit(
        &mut self,
        now: Instant,
        len: usize,
        fill: &mut dyn FnMut(&mut [u8]),
    ) -> Result<(), TxError> {
        let mut links = self.links.borrow_mut();
        if self.primary
            && links.active
            && let Some(pair) = links.pair
        {
            let mut bytes = vec![0; len];
            fill(&mut bytes);
            let frame = EthernetFrame::parse(&bytes).map_err(|_| TxError::TooLong)?;
            if !belongs(frame, pair.primary.addr, true) {
                return Err(TxError::Down);
            }
            let arp = frame.ether_type() == EtherType::Arp;
            bytes[6..12].copy_from_slice(&pair.backup.mac);
            if arp {
                bytes[HEADER_LEN + 8..HEADER_LEN + 14].copy_from_slice(&pair.backup.mac);
            }
            return links
                .backup
                .as_mut()
                .ok_or(TxError::Down)?
                .transmit(now, len, &mut |out| out.copy_from_slice(&bytes));
        }
        let port = if self.primary {
            &mut links.primary
        } else {
            &mut links.backup
        };
        port.as_mut().ok_or(TxError::Down)?.transmit(now, len, fill)
    }

    fn tx_idle(&mut self) -> bool {
        let mut links = self.links.borrow_mut();
        let port = if self.primary {
            &mut links.primary
        } else {
            &mut links.backup
        };
        port.as_mut().is_none_or(|p| p.tx_idle())
    }
}
