// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! MPTCP2b: the Linux-shaped MPTCP socket surface over the host stack.
//!
//! `MptcpSocket::open` accepts the Linux `IPPROTO_MPTCP` protocol over `AF_INET`/`AF_INET6` and
//! returns a meta-socket that behaves like a normal stream for send/recv/readiness/close. The
//! path manager adds/removes subflows, marks backup paths and reports per-subflow state; failover
//! is the default, aggregation is opt-in. Use `connect` and `join` for active wire
//! negotiation. `open` retains the prearranged transport used by lifecycle tests.
//!
//! A caller that already knows the peer lacks MP_CAPABLE passes `peer_capable = false`; the
//! socket then uses one plain TCP connection and the MPTCP options/state are never created.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use raven_abi::errno::Errno;
use raven_mptcp::{Error as MptcpError, MetaSocket};

use crate::device::Device;
use crate::event::SocketId;
use crate::ipv6_stack::IpAddr;
use crate::mptcp_bridge::StackSubflow;
use crate::mptcp_hooks::{SubflowId, SubflowOps};
use crate::mptcp_wire::{Offer, Wire};
use crate::readiness::Readiness;
use crate::socket::Kind;
use crate::stack::Stack;
use crate::{Ipv4Addr, Ipv4Config};

/// Linux `IPPROTO_MPTCP` (RFC 8684 / IANA).
pub const IPPROTO_MPTCP: i32 = 262;
/// Linux `AF_INET`.
pub const AF_INET: i32 = 2;
/// Linux `AF_INET6`.
pub const AF_INET6: i32 = 10;

/// Default TCP MSS used by a new meta-socket.
pub const DEFAULT_MSS: usize = 1460;
/// Default connection send-buffer cap.
pub const DEFAULT_SEND_CAP: usize = 1 << 20;
/// Default connection receive-memory cap.
pub const DEFAULT_RCV_CAP: usize = 1 << 20;
/// Default connection receive window.
pub const DEFAULT_WINDOW: u64 = 262_144;

/// Per-subflow state, shaped like the Linux path-manager GET_ADDR/SUBFLOWS response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubflowInfo {
    /// Stable subflow id.
    pub subflow_id: u32,
    /// Local address selected for the path.
    pub local: IpAddr,
    /// Port in the underlying TCP four-tuple.
    pub local_port: u16,
    /// Remote address.
    pub remote: IpAddr,
    /// Remote port.
    pub remote_port: u16,
    /// The path is a backup: it carries no data while a regular path is alive.
    pub backup: bool,
    /// Unacknowledged bytes last sent on this subflow.
    pub bytes_in_flight: usize,
}

struct PathInfo<D: Device> {
    stack: Rc<RefCell<Stack<D>>>,
    transport: SubflowId,
    local: IpAddr,
    remote: (IpAddr, u16),
    backup: bool,
}

struct JoinRegistration<D: Device> {
    stack: Rc<RefCell<Stack<D>>>,
    index: (u32, u32),
    id: u32,
}

impl<D: Device> Drop for JoinRegistration<D> {
    fn drop(&mut self) {
        let mut stack = self.stack.borrow_mut();
        if let Some(target) = stack.sockets.joins.remove(&self.index)
            && let Some((socket, _)) = target.waiting
        {
            let _ = stack.close(socket);
        }
    }
}

/// An MPTCP connection (meta-socket) over one or more host TCP subflows.
pub struct MptcpSocket<D: Device + 'static> {
    stack: Rc<RefCell<Stack<D>>>,
    meta: MetaSocket,
    paths: BTreeMap<u32, PathInfo<D>>,
    pending: BTreeMap<u32, PathInfo<D>>,
    joins: Vec<JoinRegistration<D>>,
    keys: Option<(u64, u64, bool)>,
    fallback: Option<SocketId>,
    closed: bool,
    reset: bool,
}

impl<D: Device> Stack<D> {
    /// Opt in a TCP listener. Generate a fresh key for each new MP_CAPABLE SYN.
    pub fn enable_mptcp_listener(
        &mut self,
        listener: SocketId,
        generate: fn() -> Result<u64, Errno>,
    ) -> Result<(), Errno> {
        let Kind::Listener { mptcp_key, .. } = &mut self.sockets.record_mut(listener)?.kind else {
            return Err(Errno::EINVAL);
        };
        *mptcp_key = Some(generate);
        Ok(())
    }
}

impl<D: Device + 'static> MptcpSocket<D> {
    /// Send an MP_CAPABLE SYN. The caller supplies a fresh unpredictable key.
    /// Call `service` after polling the participating TCP stacks.
    pub fn connect(
        stack: Rc<RefCell<Stack<D>>>,
        remote: (IpAddr, u16),
        key: u64,
    ) -> Result<Self, Errno> {
        Self::connect_bound(stack, remote, key, None, 0).map(|(_, stream)| stream)
    }

    /// Preserve an explicit bind and IP TOS on the initial subflow. Its
    /// socket ID remains the handle for options and readiness notifications.
    pub fn connect_bound(
        stack: Rc<RefCell<Stack<D>>>,
        remote: (IpAddr, u16),
        key: u64,
        port: Option<u16>,
        tos: u8,
    ) -> Result<(SocketId, Self), Errno> {
        let mut socket = Self::empty(Rc::clone(&stack));
        let offer = Offer::Primary(raven_mptcp::MpCapableHandshake::initiator(key, false));
        let id = socket.start(stack, remote, 0, false, offer, (port, tos))?;
        Ok((id, socket))
    }

    fn empty(stack: Rc<RefCell<Stack<D>>>) -> Self {
        Self {
            stack,
            meta: MetaSocket::new(
                DEFAULT_MSS,
                DEFAULT_SEND_CAP,
                DEFAULT_RCV_CAP,
                DEFAULT_WINDOW,
            ),
            paths: BTreeMap::new(),
            pending: BTreeMap::new(),
            joins: Vec::new(),
            keys: None,
            fallback: None,
            closed: false,
            reset: false,
        }
    }

    /// Adopt a freshly accepted passive connection. A plain peer stays on TCP.
    pub fn accepted(stack: Rc<RefCell<Stack<D>>>, socket: SocketId) -> Result<Option<Self>, Errno> {
        let mut owner = stack.borrow_mut();
        let Kind::Tcp(c) = &owner.sockets.record(socket)?.kind else {
            return Err(Errno::ENOTSOCK);
        };
        if !c.passive || c.multipath.is_none() {
            return Ok(None);
        }
        let (local, remote) = (c.local, c.remote.ok_or(Errno::ENOTCONN)?);
        let transport = owner.sockets.subflows.insert(socket, None)?;
        drop(owner);
        let mut stream = Self::empty(Rc::clone(&stack));
        stream.pending.insert(
            0,
            PathInfo {
                stack,
                transport,
                local,
                remote,
                backup: false,
            },
        );
        if let Err(e) = stream.service() {
            let _ = stream.close();
            return Err(e);
        }
        Ok(Some(stream))
    }

    /// Permit one authenticated incoming MP_JOIN on another interface of
    /// this listener. A token collision cannot replace an existing owner.
    pub fn allow_join(
        &mut self,
        stack: Rc<RefCell<Stack<D>>>,
        listener: SocketId,
        local_id: u8,
    ) -> Result<(), Errno> {
        let keys = self.keys.ok_or(Errno::ENOTCONN)?;
        let id = u32::from(local_id);
        if self.closed
            || id == 0
            || self.joins.len() >= raven_mptcp::MAX_PATHS - 1
            || self.joins.iter().any(|r| r.id == id)
            || self.transport_id(id).is_some()
        {
            return Err(Errno::EINVAL);
        }
        let index = (listener.0, raven_mptcp::token(keys.0));
        let mut owner = stack.borrow_mut();
        if !matches!(
            &owner.sockets.record(listener)?.kind,
            Kind::Listener {
                mptcp_key: Some(_),
                ..
            }
        ) {
            return Err(Errno::EINVAL);
        }
        let alloc::collections::btree_map::Entry::Vacant(slot) = owner.sockets.joins.entry(index)
        else {
            return Err(Errno::EEXIST);
        };
        slot.insert(crate::mptcp_wire::JoinTarget {
            keys,
            local_id,
            waiting: None,
            occupied: false,
        });
        drop(owner);
        self.joins.push(JoinRegistration { stack, index, id });
        Ok(())
    }

    /// Signal a registered alternate listener's current IPv4 address over
    /// the primary. The caller supplies only the ID and controls carrier policy.
    pub fn announce_join(&mut self, id: u8) -> Result<(), Errno> {
        let registration = self
            .joins
            .iter()
            .find(|r| r.id == u32::from(id))
            .ok_or(Errno::ENOENT)?;
        let (address, port) = {
            let other = registration.stack.borrow();
            let listener = SocketId(registration.index.0);
            let Kind::Listener { port, .. } = other.sockets.record(listener)?.kind else {
                return Err(Errno::ENOTSOCK);
            };
            if !other.socket_is_open(listener) {
                return Err(Errno::EBADF);
            }
            let config = other.ipv4_config().ok_or(Errno::EADDRNOTAVAIL)?;
            (config.addr, port)
        };
        let primary = self.transport_id(0).ok_or(Errno::ENOTCONN)?;
        let mut stack = self.stack.borrow_mut();
        let now = stack.now.as_millis();
        let Kind::Tcp(c) = &stack.sockets.record(primary)?.kind else {
            return Err(Errno::ENOTSOCK);
        };
        if !c.passive || c.local_port != port || c.local == IpAddr::V4(address) {
            return Err(Errno::EINVAL);
        }
        let wire = c.multipath.as_ref().ok_or(Errno::ENOTCONN)?;
        if let Some(signal) = wire.address_option(id, address.octets(), now) {
            stack.send_address_ack(primary, signal)?;
        }
        Ok(())
    }

    fn take_joins(&mut self) -> Result<(), Errno> {
        for registration in &self.joins {
            let mut owner = registration.stack.borrow_mut();
            let Some((socket, backup)) = owner
                .sockets
                .joins
                .get_mut(&registration.index)
                .and_then(|t| t.waiting.take())
            else {
                continue;
            };
            let Kind::Tcp(c) = &owner.sockets.record(socket)?.kind else {
                return Err(Errno::EPROTO);
            };
            let (local, remote) = (c.local, c.remote.ok_or(Errno::ENOTCONN)?);
            let transport = owner.sockets.subflows.insert(socket, None)?;
            self.pending.insert(
                registration.id,
                PathInfo {
                    stack: Rc::clone(&registration.stack),
                    transport,
                    local,
                    remote,
                    backup,
                },
            );
        }
        Ok(())
    }

    fn release_join(&self, id: u32) {
        for reg in &self.joins {
            if reg.id == id
                && let Some(target) = reg.stack.borrow_mut().sockets.joins.get_mut(&reg.index)
            {
                target.occupied = false;
            }
        }
    }

    /// Attempt MP_JOIN on a second interface using a fresh random nonce.
    /// The new path remains invisible to the scheduler until the final ACK.
    pub fn join(
        &mut self,
        stack: Rc<RefCell<Stack<D>>>,
        remote: (IpAddr, u16),
        address_id: u8,
        nonce: u32,
        backup: bool,
    ) -> Result<(), Errno> {
        let (local, peer, _) = self.keys.ok_or(Errno::ENOTCONN)?;
        if self.closed {
            return Err(Errno::EBADF);
        }
        let id = u32::from(address_id);
        // Address ID zero belongs to the initial interface. It can rejoin
        // with a fresh TCP tuple only after that transport has retired.
        if (id == 0 && !Rc::ptr_eq(&self.stack, &stack))
            || self.joins.iter().any(|reg| reg.id == id)
            || self.paths.contains_key(&id)
            || self.pending.contains_key(&id)
        {
            return Err(Errno::EINVAL);
        }
        if self.paths.len() + self.pending.len() >= raven_mptcp::MAX_PATHS {
            return Err(Errno::ENOSPC);
        }
        let offer = Offer::Join(raven_mptcp::MpJoinInitiator::new(
            local, peer, nonce, address_id, backup,
        ));
        self.start(stack, remote, id, backup, offer, (None, 0))
            .map(|_| ())
    }

    fn start(
        &mut self,
        stack: Rc<RefCell<Stack<D>>>,
        remote: (IpAddr, u16),
        id: u32,
        backup: bool,
        offer: Offer,
        bind: (Option<u16>, u8),
    ) -> Result<SocketId, Errno> {
        let wire = Wire::new(offer, self.keys);
        let mut owner = stack.borrow_mut();
        let socket = owner.connect_with_options(remote, bind.0, bind.1, |c| {
            // Reserve room for DSS with a 64-bit mapping and Data ACK.
            c.offer_timestamps = false;
            c.multipath = Some(Box::new(wire));
        })?;
        let transport = owner.sockets.subflows.insert(socket, None)?;
        let Kind::Tcp(c) = &owner.sockets.record(socket)?.kind else {
            return Err(Errno::EPROTO);
        };
        let local = c.local;
        drop(owner);
        self.pending.insert(
            id,
            PathInfo {
                stack,
                transport,
                local,
                remote,
                backup,
            },
        );
        Ok(socket)
    }

    /// TCP handle for a pending or confirmed path, local to its stack.
    #[must_use]
    pub fn transport_id(&self, id: u32) -> Option<SocketId> {
        let path = self.paths.get(&id).or_else(|| self.pending.get(&id))?;
        Some(
            path.stack
                .borrow()
                .sockets
                .subflows
                .entry(path.transport)
                .ok()?
                .socket,
        )
    }

    /// Retire only an unconfirmed outgoing JOIN superseded by a peer announcement.
    pub fn retire_pending_join(&mut self, id: u32, target: (IpAddr, u16)) -> bool {
        if id == 0
            || self.joins.iter().any(|r| r.id == id)
            || !self.pending.get(&id).is_some_and(|p| p.remote != target)
        {
            return false;
        }
        let Some(path) = self.pending.remove(&id) else {
            return false;
        };
        path.stack.borrow_mut().close_subflow(path.transport);
        true
    }

    /// Path selected by the scheduler, if any.
    #[must_use]
    pub fn active(&self) -> Option<u32> {
        self.meta.active()
    }

    /// Select an authenticated peer endpoint reachable through the candidate stack.
    pub fn peer_endpoint(
        &self,
        mut eligible: impl FnMut([u8; 4]) -> bool,
    ) -> Option<([u8; 4], Option<u16>)> {
        for path in self.paths.values() {
            let stack = path.stack.borrow();
            let socket = stack.sockets.subflows.entry(path.transport).ok()?.socket;
            let Kind::Tcp(c) = &stack.sockets.record(socket).ok()?.kind else {
                continue;
            };
            let Some(wire) = &c.multipath else { continue };
            for address in wire.peer_addresses.paths() {
                if let raven_mptcp::Address::V4(ip) = address.address
                    && eligible(ip)
                {
                    return Some((ip, address.port));
                }
            }
        }
        None
    }

    /// Promote authenticated subflows, consume DSS records from all interfaces
    /// and acknowledge only the contiguous prefix delivered by the meta-socket.
    pub fn service(&mut self) -> Result<(), Errno> {
        if self.reset {
            return Err(Errno::ECONNRESET);
        }
        if self.closed {
            return Err(Errno::EBADF);
        }
        if self.pending.is_empty() && self.keys.is_none() {
            return Ok(());
        }
        self.take_joins()?;
        for id in self.pending.keys().copied().collect::<Vec<_>>() {
            let path = &self.pending[&id];
            let mut stack = path.stack.borrow_mut();
            let now = stack.now.as_millis();
            let socket = stack.sockets.subflows.entry(path.transport)?.socket;
            let record = stack.sockets.record_mut(socket)?;
            let Kind::Tcp(c) = &mut record.kind else {
                return Err(Errno::EPROTO);
            };
            let mut failed = record.closed;
            if !failed
                && let Some(wire) = &mut c.multipath
                && !wire.confirmed
            {
                match wire.retry_control(now) {
                    Ok(false) => continue,
                    Ok(true) => {
                        let _ = stack.send_ack_for(socket);
                        continue;
                    }
                    Err(()) => failed = true,
                }
            }
            let keys = c.multipath.as_ref().and_then(|wire| wire.keys);
            // A mapping slightly above the payload ceiling takes two TX
            // descriptors. Keep room for probes above the current path MSS.
            let ceiling = c.payload_limit(c.plp_ceiling);
            drop(stack);
            let path = self.pending.remove(&id).ok_or(Errno::ENOENT)?;
            if failed {
                path.stack.borrow_mut().close_subflow(path.transport);
                self.release_join(id);
                if self.keys.is_none() {
                    self.reset = true;
                    self.closed = true;
                    return Err(Errno::ECONNRESET);
                }
                continue;
            }
            if keys.is_none() && id == 0 {
                path.stack
                    .borrow_mut()
                    .sockets
                    .subflows
                    .release(path.transport);
                self.fallback = Some(socket);
                return Ok(());
            }
            self.keys = keys;
            self.meta.limit_mapping_size(ceiling);
            self.meta
                .add_subflow(
                    id,
                    path.backup,
                    Box::new(StackSubflow::new(Rc::clone(&path.stack), path.transport)),
                )
                .map_err(map_meta)?;
            self.paths.insert(id, path);
        }
        if self.keys.is_none() {
            return Err(Errno::EAGAIN);
        }
        let mut highest_ack = self.meta.snd_una();
        for path in self.paths.values() {
            let mut stack = path.stack.borrow_mut();
            let socket = stack.sockets.subflows.entry(path.transport)?.socket;
            let record = stack.sockets.record_mut(socket)?;
            let Kind::Tcp(c) = &mut record.kind else {
                continue;
            };
            let Some(wire) = &mut c.multipath else {
                continue;
            };
            if let Some(ack) = wire.peer_ack.take()
                && ack <= self.meta.sent_prefix()
            {
                highest_ack = highest_ack.max(ack);
            }
            while let Some(&(mapping, fin)) = wire.rx.front() {
                let len = usize::from(mapping.data_len);
                if record.rx.len() < len {
                    break;
                }
                let payload = crate::tcp_data::queue_range(&record.rx, 0, len);
                match self.meta.receive(&mapping, &payload, fin) {
                    Ok(()) => {}
                    Err(MptcpError::MemoryLimit) => break,
                    Err(_) => return Err(Errno::EPROTO),
                }
                record.rx.drain(..len);
                wire.rx.pop_front();
            }
        }
        let mut retired = Vec::new();
        for (&id, path) in &self.paths {
            let mut stack = path.stack.borrow_mut();
            let now = stack.now.as_millis();
            let socket = stack.sockets.subflows.entry(path.transport)?.socket;
            let record = stack.sockets.record_mut(socket)?;
            if record.closed {
                retired.push(id);
                continue;
            }
            if let Kind::Tcp(c) = &mut record.kind
                && let Some(wire) = &mut c.multipath
            {
                let ack = self
                    .meta
                    .data_ack()
                    .wrapping_add(u64::from(self.meta.peer_fin()));
                wire.acknowledge(highest_ack);
                let echo = wire.take_echo();
                // Leave the cumulative Data ACK pending during carrier loss.
                // The next service after recovery sends one current ACK.
                if self.meta.is_alive(id)
                    && (wire.data_ack != ack || wire.retry_control(now).unwrap_or(false))
                {
                    wire.data_ack = ack;
                    let _ = stack.send_ack_for(socket);
                }
                if let Some(echo) = echo {
                    let _ = stack.send_address_ack(socket, echo);
                }
            }
        }
        // ACK processing can itself pump queued data through any stack.
        // Drop all interface borrows before entering the scheduler.
        self.meta.ack(highest_ack);
        for id in retired {
            self.remove_path(id)?;
        }
        if self.paths.is_empty() && self.pending.is_empty() && !self.meta.peer_fin() {
            self.joins.clear();
            self.closed = true;
            self.reset = true;
            return Err(Errno::ECONNRESET);
        }
        self.meta.refresh();
        Ok(())
    }

    /// Open an MPTCP socket to `remote`.
    ///
    /// `family` must agree with `remote` (`AF_INET`/`AF_INET6`), `protocol` must be
    /// [`IPPROTO_MPTCP`]. `local_if` selects the IPv4 source for the primary path (or `None` for
    /// the configured address). If `peer_capable` is false the socket falls back to one plain
    /// TCP connection, exactly as a non-MPTCP peer requires.
    pub fn open(
        stack: Rc<RefCell<Stack<D>>>,
        family: i32,
        protocol: i32,
        remote: (IpAddr, u16),
        local_if: Option<Ipv4Addr>,
        peer_capable: bool,
    ) -> Result<Self, Errno> {
        if protocol != IPPROTO_MPTCP {
            return Err(Errno::EINVAL);
        }
        match (family, remote.0) {
            (AF_INET, IpAddr::V4(_)) | (AF_INET6, IpAddr::V6(_)) => {}
            (AF_INET | AF_INET6, _) => return Err(Errno::EAFNOSUPPORT),
            _ => return Err(Errno::EAFNOSUPPORT),
        }
        if !peer_capable {
            let socket = stack.borrow_mut().tcp_connect(remote, None)?;
            return Ok(Self {
                stack,
                meta: MetaSocket::new(
                    DEFAULT_MSS,
                    DEFAULT_SEND_CAP,
                    DEFAULT_RCV_CAP,
                    DEFAULT_WINDOW,
                ),
                paths: BTreeMap::new(),
                pending: BTreeMap::new(),
                joins: Vec::new(),
                keys: None,
                fallback: Some(socket),
                closed: false,
                reset: false,
            });
        }

        let subflow = stack.borrow_mut().open_subflow(remote, local_if)?;
        let local = local_address(&stack.borrow(), local_if);
        let mut meta = MetaSocket::new(
            DEFAULT_MSS,
            DEFAULT_SEND_CAP,
            DEFAULT_RCV_CAP,
            DEFAULT_WINDOW,
        );
        meta.add_subflow(
            subflow.0,
            false,
            Box::new(StackSubflow::new(Rc::clone(&stack), subflow)),
        )
        .map_err(map_meta)?;
        let mut paths = BTreeMap::new();
        paths.insert(
            subflow.0,
            PathInfo {
                stack: Rc::clone(&stack),
                transport: subflow,
                local,
                remote,
                backup: false,
            },
        );
        Ok(Self {
            stack,
            meta,
            paths,
            pending: BTreeMap::new(),
            joins: Vec::new(),
            keys: None,
            fallback: None,
            closed: false,
            reset: false,
        })
    }

    /// Whether the connection fell back to plain TCP.
    #[must_use]
    pub fn is_fallback(&self) -> bool {
        self.fallback.is_some()
    }

    /// Whether the connection is closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Send bytes on the connection.
    pub fn send(&mut self, data: &[u8]) -> Result<usize, Errno> {
        self.service()?;
        match self.fallback {
            Some(socket) => self.stack.borrow_mut().send(socket, data),
            None => self.meta.send(data).map_err(map_meta),
        }
    }

    /// Read in-order connection bytes.
    pub fn recv(&mut self, buffer: &mut [u8]) -> Result<usize, Errno> {
        if let Err(error) = self.service()
            && !(self.reset && self.meta.readable())
        {
            return Err(error);
        }
        if self.keys.is_some() {
            if !buffer.is_empty() && !self.meta.readable() {
                return Err(Errno::EAGAIN);
            }
            return Ok(self.meta.read(buffer));
        }
        match self.fallback {
            Some(socket) => self.stack.borrow_mut().recv(socket, buffer),
            None => {
                self.meta.refresh();
                let id = self.meta.active().ok_or(Errno::ENOTCONN)?;
                let path = self.paths.get(&id).ok_or(Errno::ENOTCONN)?;
                path.stack.borrow_mut().recv_from(path.transport, buffer)
            }
        }
    }

    /// Live readiness: current connection bytes and path health.
    #[must_use]
    pub fn readiness(&self) -> Readiness {
        if self.reset || self.keys.is_some() || !self.pending.is_empty() {
            return Readiness {
                readable: self.meta.readable(),
                writable: !self.closed && self.meta.active().is_some() && self.meta.writable(),
                hup: self.closed || self.meta.peer_fin(),
                error: self.reset,
            };
        }
        match self.fallback {
            Some(socket) => Stack::readiness(&*self.stack.borrow(), socket).unwrap_or(Readiness {
                readable: false,
                writable: false,
                hup: true,
                error: true,
            }),
            None => {
                let Some(path) = self.meta.active().and_then(|id| self.paths.get(&id)) else {
                    return Readiness {
                        readable: false,
                        writable: false,
                        hup: true,
                        error: false,
                    };
                };
                SubflowOps::readiness(&*path.stack.borrow(), path.transport)
            }
        }
    }

    /// Add a path (Linux `ADD_ADDR` equivalent) and return its subflow id.
    pub fn add_path(
        &mut self,
        remote: (IpAddr, u16),
        local_if: Option<Ipv4Addr>,
        backup: bool,
    ) -> Result<u32, Errno> {
        self.add_path_on(Rc::clone(&self.stack), remote, local_if, backup)
    }

    /// Add a subflow on a separately addressed stack. Transport IDs are
    /// local to the stack; meta-socket path IDs must be unique across NICs.
    pub fn add_path_on(
        &mut self,
        stack: Rc<RefCell<Stack<D>>>,
        remote: (IpAddr, u16),
        local_if: Option<Ipv4Addr>,
        backup: bool,
    ) -> Result<u32, Errno> {
        if self.fallback.is_some() || self.keys.is_some() || !self.pending.is_empty() {
            return Err(Errno::EOPNOTSUPP);
        }
        if self.closed {
            return Err(Errno::EBADF);
        }
        if self.paths.len() >= raven_mptcp::MAX_PATHS {
            return Err(Errno::ENOSPC);
        }
        let subflow = stack.borrow_mut().open_subflow(remote, local_if)?;
        let mut id = subflow.0;
        while self.paths.contains_key(&id) {
            id = id.wrapping_add(1);
        }
        let local = local_address(&stack.borrow(), local_if);
        self.meta
            .add_subflow(
                id,
                backup,
                Box::new(StackSubflow::new(Rc::clone(&stack), subflow)),
            )
            .map_err(map_meta)?;
        self.paths.insert(
            id,
            PathInfo {
                stack,
                transport: subflow,
                local,
                remote,
                backup,
            },
        );
        Ok(id)
    }

    /// Update carrier state without tearing down the other NIC or changing
    /// path priority. Unacknowledged mappings are reinjected by MetaSocket.
    pub fn set_path_available(&mut self, id: u32, up: bool) -> Result<(), Errno> {
        if self.closed {
            return Err(Errno::EBADF);
        }
        if !self.paths.contains_key(&id) {
            return Err(Errno::ENOENT);
        }
        self.meta.set_alive(id, up).map_err(map_meta)
    }

    /// Remove a path (Linux `REMOVE_ADDR` equivalent).
    pub fn remove_path(&mut self, subflow_id: u32) -> Result<(), Errno> {
        if self.paths.remove(&subflow_id).is_none() {
            return Err(Errno::ENOENT);
        }
        self.release_join(subflow_id);
        self.meta.remove_subflow(subflow_id).map_err(map_meta)
    }

    /// Mark a path as backup or regular (Linux `SET_FLAGS` backup/unbackup).
    pub fn set_backup(&mut self, subflow_id: u32, backup: bool) -> Result<(), Errno> {
        let path = self.paths.get_mut(&subflow_id).ok_or(Errno::ENOENT)?;
        path.backup = backup;
        self.meta.set_backup(subflow_id, backup).map_err(map_meta)
    }

    /// Enable or disable aggregation. Off by default: failover with idle backups.
    pub fn set_aggregation(&mut self, enabled: bool) {
        self.meta.set_aggregation(enabled);
    }

    /// Whether aggregation is enabled.
    #[must_use]
    pub fn aggregation(&self) -> bool {
        self.meta.aggregation()
    }

    /// Per-subflow state in subflow-id order.
    #[must_use]
    pub fn subflows(&self) -> Vec<SubflowInfo> {
        self.paths
            .iter()
            .map(|(id, path)| SubflowInfo {
                subflow_id: *id,
                local: path.local,
                local_port: self
                    .transport_id(*id)
                    .and_then(|socket| path.stack.borrow().socket_info(socket).ok())
                    .map_or(0, |info| info.local.1),
                remote: path.remote.0,
                remote_port: path.remote.1,
                backup: path.backup,
                bytes_in_flight: self.meta.bytes_in_flight(*id),
            })
            .collect()
    }

    /// Queue a connection-level DATA_FIN while preserving the read half.
    pub fn shutdown_write(&mut self) -> Result<(), Errno> {
        self.service()?;
        if let Some(socket) = self.fallback {
            return self.stack.borrow_mut().shutdown_write(socket);
        }
        self.meta.close();
        Ok(())
    }

    /// Close all active and pending transports.
    pub fn close(&mut self) -> Result<(), Errno> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.joins.clear();
        for path in core::mem::take(&mut self.pending).into_values() {
            path.stack.borrow_mut().close_subflow(path.transport);
        }
        match self.fallback {
            Some(socket) => self.stack.borrow_mut().close(socket),
            None => {
                self.meta.close();
                self.meta.close_paths();
                Ok(())
            }
        }
    }
}

fn local_address<D: Device>(stack: &Stack<D>, local_if: Option<Ipv4Addr>) -> IpAddr {
    local_if
        .map(IpAddr::V4)
        .or_else(|| stack.ipv4.map(|config: Ipv4Config| IpAddr::V4(config.addr)))
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

fn map_meta(error: MptcpError) -> Errno {
    match error {
        MptcpError::WouldBlock => Errno::EAGAIN,
        MptcpError::Closed => Errno::EPIPE,
        _ => Errno::EINVAL,
    }
}
