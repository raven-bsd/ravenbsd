// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! RFC 8684 subflow. Translate the meta-socket's zero-based offsets to
//! wire sequence numbers only here. TCP owns retransmission and segmentation.

use crate::syncache::PassiveHandshake;
use alloc::{
    collections::{BTreeMap, VecDeque},
    vec::Vec,
};
use raven_abi::errno::Errno;
use raven_mptcp::{
    Address, DataSequenceSignal, Mapping, MpCapableHandshake, MpJoinInitiator, MptcpOption, dss,
    initial_data_seq, option::parse_options,
};

pub(crate) enum Offer {
    Primary(MpCapableHandshake),
    Join(MpJoinInitiator),
    Joined,
}

/// One alternate per registered interface and connection. A completed JOIN
/// waits here for its owner; it never enters the listener's accept queue.
pub(crate) struct JoinTarget {
    pub keys: (u64, u64, bool),
    pub local_id: u8,
    pub waiting: Option<(crate::SocketId, bool)>,
    pub occupied: bool,
}

impl crate::syncache::Passive {
    pub fn syn(
        listener: crate::SocketId,
        key: fn() -> Result<u64, Errno>,
        options: &[u8],
        table: &crate::socket::SocketTable,
    ) -> Result<Option<Self>, ()> {
        let options = parse_options(options).map_err(|_| ())?;
        if options.is_empty() {
            return Ok(None);
        }
        let (handshake, reply) = match options.as_slice() {
            [syn @ MptcpOption::MpCapable { .. }] => {
                let mut h = MpCapableHandshake::responder(key().map_err(|_| ())?, false);
                let reply = h.accept_syn(syn).map_err(|_| ())?;
                (PassiveHandshake::Primary(h), reply)
            }
            [syn @ MptcpOption::MpJoinSyn { token, backup, .. }] => {
                let target = table
                    .joins
                    .get(&(listener.0, *token))
                    .filter(|t| !t.occupied)
                    .ok_or(())?;
                let (local, peer, _) = target.keys;
                let nonce = key().map_err(|_| ())? as u32;
                let mut responder =
                    raven_mptcp::MpJoinResponder::new(peer, local, nonce, target.local_id, *backup);
                let reply = responder.accept_syn(syn).map_err(|_| ())?;
                (
                    PassiveHandshake::Join {
                        responder,
                        keys: target.keys,
                        backup: *backup,
                    },
                    reply,
                )
            }
            _ => return Err(()),
        };
        Ok(Some(Self {
            listener: listener.0,
            handshake,
            reply,
        }))
    }

    pub fn finish(self, options: &[u8]) -> Result<Option<Wire>, ()> {
        let options = parse_options(options).map_err(|_| ())?;
        let mut handshake = match self.handshake {
            PassiveHandshake::Primary(h) => h,
            PassiveHandshake::Join {
                responder, keys, ..
            } => {
                let [ack] = options.as_slice() else {
                    return Err(());
                };
                responder.accept_ack(ack).map_err(|_| ())?;
                let mut wire = Wire::new(Offer::Joined, Some(keys));
                wire.initialize_sequences()?;
                wire.confirmed = true;
                return Ok(Some(wire));
            }
        };
        if options.is_empty() {
            return Ok(None);
        }
        let [
            ack @ MptcpOption::MpCapable {
                version: raven_mptcp::option::VERSION,
                ..
            },
        ] = options.as_slice()
        else {
            return Err(());
        };
        handshake.accept_ack(ack).map_err(|_| ())?;
        let keys = (
            handshake.local_key(),
            handshake.remote_key().ok_or(())?,
            handshake.checksum_required(),
        );
        let mut wire = Wire::new(Offer::Primary(handshake), Some(keys));
        wire.initialize_sequences()?;
        wire.confirmed = true;
        Ok(Some(wire))
    }
}

pub(crate) struct Wire {
    offer: Offer,
    third: Option<MptcpOption>,
    pub confirmed: bool,
    pub keys: Option<(u64, u64, bool)>,
    tx_base: u64,
    rx_base: u64,
    checksum: bool,
    pub data_ack: u64,
    pub peer_ack: Option<u64>,
    pub ack_reference: u64,
    partial: Option<(Mapping, bool, usize)>,
    // Payload stays in TCP's bounded reassembly queue. Keep just its DSS
    // metadata until the missing prefix arrives, keyed by TCP sequence.
    deferred: BTreeMap<u32, Option<DataSequenceSignal>>,
    pub fin: Option<u64>,
    retry_at: Option<i64>,
    backoff: u8,
    tx: VecDeque<Mapping>,
    pub rx: VecDeque<(Mapping, bool)>,
    // Only populated for the duration of a standalone address ACK.
    address_signal: Option<MptcpOption>,
    address_busy_until: Option<i64>,
    // At most one entry per registered alternate listener, never allocated by input.
    announcements: BTreeMap<u8, Announcement>,
    pub peer_addresses: raven_mptcp::PathManager,
    echo: Option<MptcpOption>,
}

struct Announcement {
    address: [u8; 4],
    retry_at: i64,
    attempts: u8,
}

// Linux net/mptcp/pm_kernel.c: initial announcement plus ADD_ADDR_RETRANS_MAX.
const ADD_ADDR_ATTEMPTS: u8 = 1 + 3;

impl Wire {
    pub fn new(offer: Offer, keys: Option<(u64, u64, bool)>) -> Self {
        Self {
            offer,
            keys,
            third: None,
            confirmed: false,
            tx_base: 0,
            rx_base: 0,
            checksum: false,
            data_ack: 0,
            peer_ack: None,
            ack_reference: 0,
            partial: None,
            deferred: BTreeMap::new(),
            fin: None,
            retry_at: None,
            backoff: 0,
            tx: VecDeque::new(),
            rx: VecDeque::new(),
            address_signal: None,
            address_busy_until: None,
            announcements: BTreeMap::new(),
            peer_addresses: raven_mptcp::PathManager::new(),
            echo: None,
        }
    }

    /// RFC 8684 §3.4.1: same listener port, so omit it on the wire and
    /// authenticate two zero octets in its place. Only retry unconfirmed IDs.
    pub fn address_option(&self, id: u8, address: [u8; 4], now: i64) -> Option<MptcpOption> {
        let (local, peer, _) = self.keys?;
        if !self.confirmed || self.fin.is_some() || self.address_busy_until.is_some_and(|t| now < t)
        {
            return None;
        }
        if let Some(old) = self.announcements.get(&id) {
            if old.address != address {
                // Withdraw the previous lease before reusing its address ID.
                return Some(MptcpOption::RemoveAddr(raven_mptcp::RemoveIds {
                    ids: alloc::vec![id],
                }));
            }
            if old.attempts >= ADD_ADDR_ATTEMPTS || now < old.retry_at {
                return None;
            }
        }
        Some(MptcpOption::AddAddr {
            echo: false,
            address_id: id,
            address: Address::V4(address),
            port: None,
            hmac: Some(Self::address_tag(local, peer, id, address, None)),
        })
    }

    fn address_tag(local: u64, peer: u64, id: u8, address: [u8; 4], port: Option<u16>) -> [u8; 8] {
        let mut key = [0; 16];
        key[..8].copy_from_slice(&local.to_be_bytes());
        key[8..].copy_from_slice(&peer.to_be_bytes());
        let mut message = [0; 7];
        message[0] = id;
        message[1..5].copy_from_slice(&address);
        message[5..].copy_from_slice(&port.unwrap_or(0).to_be_bytes());
        let digest = raven_mptcp::hmac_sha256(&key, &message);
        let mut tag = [0; 8];
        tag.copy_from_slice(&digest[24..]);
        tag
    }

    pub fn take_echo(&mut self) -> Option<MptcpOption> {
        self.echo.take()
    }

    pub fn begin_address_ack(&mut self, signal: MptcpOption) {
        self.address_signal = Some(signal);
    }

    pub fn sending_address(&self) -> bool {
        self.address_signal.is_some()
    }

    pub fn finish_address_ack(&mut self, sent: bool, now: i64, rto_ms: i64) {
        let signal = self.address_signal.take();
        self.address_busy_until = (!sent).then(|| now.saturating_add(rto_ms));
        if !sent {
            return;
        }
        match signal {
            Some(MptcpOption::RemoveAddr(old)) => {
                for id in old.ids {
                    self.announcements.remove(&id);
                }
            }
            Some(MptcpOption::AddAddr {
                address_id,
                address: Address::V4(address),
                echo: false,
                ..
            }) => {
                let entry = self
                    .announcements
                    .entry(address_id)
                    .or_insert(Announcement {
                        address,
                        retry_at: now,
                        attempts: 0,
                    });
                entry.retry_at = now.saturating_add(rto_ms.saturating_mul(1 << entry.attempts));
                entry.attempts += 1;
            }
            _ => {}
        }
    }

    pub fn synack(&mut self, options: &[u8]) -> Result<bool, ()> {
        let parsed = parse_options(options).map_err(|_| ())?;
        self.third = Some(match &mut self.offer {
            Offer::Joined => return Err(()),
            Offer::Primary(handshake) => {
                if parsed.is_empty() {
                    return Ok(false);
                }
                let [option] = parsed.as_slice() else {
                    return Err(());
                };
                let third = handshake.accept_synack(option).map_err(|_| ())?;
                self.keys = Some((
                    handshake.local_key(),
                    handshake.remote_key().ok_or(())?,
                    handshake.checksum_required(),
                ));
                third
            }
            Offer::Join(handshake) => {
                let [option] = parsed.as_slice() else {
                    return Err(());
                };
                handshake.accept_synack(option).map_err(|_| ())?
            }
        });
        self.initialize_sequences()?;
        Ok(true)
    }

    fn initialize_sequences(&mut self) -> Result<(), ()> {
        let (local, remote, checksum) = self.keys.ok_or(())?;
        self.checksum = checksum;
        self.tx_base = initial_data_seq(local).wrapping_add(1);
        self.rx_base = initial_data_seq(remote).wrapping_add(1);
        Ok(())
    }

    pub fn sent_ack(&mut self, now: i64) {
        if self.third.is_some() && matches!(self.offer, Offer::Primary(_)) {
            self.third = None;
            self.confirmed = true;
        }
        if (self.third.is_some() || self.fin.is_some()) && self.retry_at.is_none() {
            self.retry_at = Some(now.saturating_add(1000));
        }
    }

    // Neither the final MP_JOIN ACK nor a standalone DATA_FIN occupies TCP
    // sequence space. The ordinary TCP retransmission timer cannot cover them.
    pub fn retry_control(&mut self, now: i64) -> Result<bool, ()> {
        if self.retry_at.is_none_or(|deadline| now < deadline) {
            return Ok(false);
        }
        if !self.confirmed && self.backoff >= 4 {
            return Err(());
        }
        self.backoff = (self.backoff + 1).min(5);
        self.retry_at = Some(now.saturating_add(1000 << self.backoff));
        Ok(true)
    }

    pub fn acknowledge(&mut self, highest: u64) {
        self.ack_reference = highest;
        if self.fin.is_some_and(|dsn| highest > dsn) {
            self.fin = None;
            self.retry_at = None;
            self.backoff = 0;
        }
    }

    pub fn queue(&mut self, mut mapping: Mapping) -> Result<(), raven_mptcp::Error> {
        if !self.confirmed || self.tx.len() >= 1024 {
            return Err(raven_mptcp::Error::WouldBlock);
        }
        mapping.subflow_seq = mapping.subflow_seq.wrapping_add(1);
        self.tx.push_back(mapping);
        Ok(())
    }

    pub fn retire(&mut self, ssn: u32) {
        while self.tx.front().is_some_and(|m| {
            crate::seq::seq_ge(ssn, m.subflow_seq.wrapping_add(u32::from(m.data_len)))
        }) {
            self.tx.pop_front();
        }
    }

    fn range(&self, ssn: u32) -> Result<(&Mapping, u32), Errno> {
        self.tx
            .iter()
            .find_map(|m| {
                let off = ssn.wrapping_sub(m.subflow_seq);
                (off < u32::from(m.data_len)).then_some((m, off))
            })
            .ok_or(Errno::EPROTO)
    }

    pub fn remaining(&self, ssn: u32) -> Result<u32, Errno> {
        let (m, off) = self.range(ssn)?;
        Ok(u32::from(m.data_len) - off)
    }

    pub fn output(&self, syn: bool, ssn: u32, data: &[u8]) -> Result<Vec<u8>, Errno> {
        if syn {
            return Ok(match &self.offer {
                Offer::Joined => return Err(Errno::EPROTO),
                Offer::Primary(h) => h.syn(),
                Offer::Join(h) => h.syn(),
            }
            .to_vec());
        }
        if let Some(third) = &self.third {
            if !data.is_empty() {
                return Err(Errno::EAGAIN);
            }
            return Ok(third.to_vec());
        }
        if !self.confirmed {
            return Err(Errno::EAGAIN);
        }
        if data.is_empty()
            && let Some(signal) = &self.address_signal
        {
            return Ok(signal.to_vec());
        }
        let mapping = if data.is_empty() {
            self.fin.map(|offset| {
                let dsn = self.tx_base.wrapping_add(offset);
                Mapping {
                    data_seq: dsn,
                    subflow_seq: 0,
                    data_len: 1,
                    dsn_64: true,
                    checksum: self.checksum.then(|| dss::checksum(dsn, 0, 1, &[])),
                }
            })
        } else {
            let (m, off) = self.range(ssn)?;
            let len = u16::try_from(data.len()).map_err(|_| Errno::EMSGSIZE)?;
            if u32::from(len) + off > u32::from(m.data_len) {
                return Err(Errno::EPROTO);
            }
            let dsn = self
                .tx_base
                .wrapping_add(m.data_seq)
                .wrapping_add(u64::from(off));
            Some(Mapping {
                data_seq: dsn,
                subflow_seq: ssn,
                data_len: len,
                dsn_64: true,
                checksum: self.checksum.then(|| dss::checksum(dsn, ssn, len, data)),
            })
        };
        Ok(MptcpOption::Dss(DataSequenceSignal {
            mapping,
            data_fin: data.is_empty() && self.fin.is_some(),
            data_ack: Some(self.rx_base.wrapping_add(self.data_ack)),
            ack_64: true,
        })
        .to_vec())
    }

    // Linux may describe several segments with one mapping. Keep incomplete
    // bytes in TCP's bounded receive queue. A repeated DSS must describe
    // exactly the same range; only expose it when the whole checksum passes.
    fn receive_mapping(
        &mut self,
        signal: Option<&DataSequenceSignal>,
        ssn: u32,
        data: &[u8],
        queued: &VecDeque<u8>,
    ) -> bool {
        let announced = signal.and_then(|s| s.mapping.map(|m| (m, s.data_fin)));
        if announced.is_none() && data.is_empty() {
            return signal.is_none_or(|s| !s.data_fin);
        }
        let (m, fin, used) = if let Some(partial) = self.partial {
            if announced.is_some_and(|pair| pair != (partial.0, partial.1)) {
                return false;
            }
            partial
        } else if let Some((m, fin)) = announced {
            (m, fin, 0)
        } else {
            return false;
        };
        let expected = if data.is_empty() && fin && m.data_len == 1 {
            0
        } else {
            ssn.wrapping_sub(used as u32)
        };
        let total = usize::from(m.data_len).saturating_sub(usize::from(fin));
        if m.subflow_seq != expected
            || used + data.len() > total
            || used > queued.len()
            || m.data_len == 0
            || self.rx.len() >= 1024
            || m.checksum.is_some() != self.checksum
        {
            return false;
        }
        let dsn = if m.dsn_64 {
            m.data_seq
        } else {
            expand(m.data_seq, self.rx_base.wrapping_add(self.data_ack))
        };
        let relative = dsn.wrapping_sub(self.rx_base);
        if relative
            > self
                .data_ack
                .saturating_add(crate::mptcp_socket::DEFAULT_WINDOW)
        {
            return false;
        }
        if used + data.len() < total {
            self.partial = Some((m, fin, used + data.len()));
            return true;
        }
        if let Some(sum) = m.checksum {
            let mut payload = crate::tcp_data::queue_range(queued, queued.len() - used, used);
            payload.extend_from_slice(data);
            if !dss::verify_checksum(dsn, expected, m.data_len, &payload, sum) {
                return false;
            }
        }
        self.partial = None;
        self.rx.push_back((
            Mapping {
                data_seq: relative,
                data_len: total as u16,
                ..m
            },
            fin,
        ));
        true
    }

    pub fn defer(&mut self, seq: u32, options: &[u8]) -> bool {
        if !self.confirmed {
            return false;
        }
        let Ok(parsed) = parse_options(options) else {
            return false;
        };
        let signal = match parsed.as_slice() {
            [] => None,
            [MptcpOption::Dss(s)] if !s.data_fin => Some(s.clone()),
            _ => return false,
        };
        self.deferred.insert(seq, signal);
        true
    }

    pub fn reassemble(&mut self, seq: u32, ssn: u32, data: &[u8], queued: &VecDeque<u8>) -> bool {
        let Some(signal) = self.deferred.remove(&seq) else {
            return false;
        };
        // The original ACK can be stale by now. Only consume the mapping.
        !data.is_empty() && self.receive_mapping(signal.as_ref(), ssn, data, queued)
    }

    pub fn input(
        &mut self,
        options: &[u8],
        ssn: u32,
        data: &[u8],
        queued: &VecDeque<u8>,
        ack_only: bool,
    ) -> bool {
        let Ok(parsed) = parse_options(options) else {
            return false;
        };
        let mut signals = parsed.iter().filter_map(|o| match o {
            MptcpOption::Dss(s) => Some(s),
            _ => None,
        });
        // RFC 8684 §3.1: data on the final MP_CAPABLE ACK has an
        // implicit first mapping with SSN 1, starting at the peer IDSN+1.
        let first = match parsed.as_slice() {
            [
                MptcpOption::MpCapable {
                    data_level_length: Some(len),
                    checksum,
                    sender_key: Some(remote),
                    receiver_key: Some(local),
                    ..
                },
            ] if ssn == 1 && self.keys == Some((*local, *remote, self.checksum)) => {
                Some(DataSequenceSignal {
                    mapping: Some(Mapping {
                        data_seq: self.rx_base,
                        subflow_seq: 1,
                        data_len: *len,
                        checksum: *checksum,
                        dsn_64: true,
                    }),
                    data_ack: None,
                    ack_64: false,
                    data_fin: false,
                })
            }
            _ => None,
        };
        let signal = signals.next().or(first.as_ref());
        // An ACK ahead of rcv_nxt must never confirm a handshake, start a
        // mapping or deliver a DATA_FIN across the missing subflow bytes.
        if ack_only
            && (!self.confirmed || signal.is_some_and(|s| s.mapping.is_some() || s.data_fin))
        {
            return false;
        }
        if signals.next().is_some() || !self.receive_mapping(signal, ssn, data, queued) {
            return false;
        }
        for option in &parsed {
            if let MptcpOption::RemoveAddr(ids) = option {
                for id in &ids.ids {
                    let _ = self.peer_addresses.remove(*id);
                }
            }
            if let MptcpOption::AddAddr {
                echo: false,
                address_id,
                address: Address::V4(ip),
                port,
                hmac: Some(tag),
            } = option
                && let Some((local, peer, _)) = self.keys
                && self.confirmed
                && *address_id != 0
                && *port != Some(0)
                && !matches!(ip[0], 0 | 127 | 224..=255)
                && raven_mptcp::crypto::tag_eq(
                    tag,
                    &Self::address_tag(peer, local, *address_id, *ip, *port),
                )
            {
                let path = raven_mptcp::Path::new(*address_id, Address::V4(*ip), *port);
                if self.peer_addresses.get(*address_id) == Some(&path)
                    || self.peer_addresses.announce(path).is_ok()
                {
                    self.echo = Some(MptcpOption::AddAddr {
                        echo: true,
                        address_id: *address_id,
                        address: path.address,
                        port: *port,
                        hmac: None,
                    });
                }
            }
            if let MptcpOption::AddAddr {
                echo: true,
                address_id,
                address: Address::V4(ip),
                port: None,
                hmac: None,
            } = option
                && let Some(sent) = self.announcements.get_mut(address_id)
                && sent.address == *ip
            {
                sent.attempts = ADD_ADDR_ATTEMPTS;
            }
        }
        if let Some(signal) = signal
            && let Some(ack) = signal.data_ack
        {
            let value = if signal.ack_64 {
                ack
            } else {
                expand(ack, self.tx_base.wrapping_add(self.ack_reference))
            };
            let offset = value.wrapping_sub(self.tx_base);
            self.peer_ack = Some(offset);
        }
        if matches!(self.offer, Offer::Join(_)) && self.third.take().is_some() {
            self.confirmed = true;
            self.retry_at = None;
            self.backoff = 0;
        }
        true
    }
}

fn expand(low: u64, reference: u64) -> u64 {
    let delta = (low as u32).wrapping_sub(reference as u32) as i32;
    reference.wrapping_add_signed(i64::from(delta))
}
