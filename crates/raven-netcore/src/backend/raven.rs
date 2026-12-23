// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The native `raven-tcpip` implementation of [`StackBackend`].

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use crate::backend::StackBackend;
use crate::backend::counting::{CountingDevice, SharedCounters};
use crate::{
    CoreSocket, Event, InterfaceCounters, Ipv4Addr, RouteEntry, SocketId, SocketState,
    SocketTransport,
};
use raven_abi::errno::Errno;
use raven_tcpip::{self as native, Device, Instant, IpAddr, Ipv4Config, Stack, StackConfig};

/// The native stack behind [`StackBackend`].
pub struct RavenTcpipBackend<D: Device> {
    // Subflows and ordinary sockets must use the same ARP cache, packet
    // filter, queues and timers. No stack borrow spans a scheduler call.
    stack: Rc<RefCell<Stack<CountingDevice<D>>>>,
    counters: SharedCounters,
    rx_drops: u64,
    notified_closed: BTreeSet<u32>,
    accepted: BTreeSet<u32>,
    listeners: BTreeMap<u16, usize>,
    udp_ports: BTreeMap<u32, u16>,
    udp_remotes: BTreeMap<u32, (Ipv4Addr, u16)>,
    icmp_ids: BTreeMap<u32, (u16, Option<Ipv4Addr>)>,
    pending_udp: Vec<(SocketId, Vec<u8>, (Ipv4Addr, u16))>,
    pending_udp_bytes: usize,
    options: BTreeMap<(u32, u32), i32>,
}

#[cfg(feature = "mptcp")]
pub type Multipath<D> = native::MptcpSocket<CountingDevice<D>>;

#[cfg(feature = "mptcp")]
impl<D: Device + 'static> RavenTcpipBackend<D> {
    pub fn listen_multipath(
        &self,
        listener: SocketId,
        generate: fn() -> Result<u64, Errno>,
    ) -> Result<(), Errno> {
        self.stack
            .borrow_mut()
            .enable_mptcp_listener(Self::native(listener), generate)
    }

    pub fn accepted_multipath(&self, socket: SocketId) -> Result<Option<Multipath<D>>, Errno> {
        Multipath::accepted(Rc::clone(&self.stack), Self::native(socket))
    }

    pub fn allow_multipath_join(
        &self,
        stream: &mut Multipath<D>,
        listener: SocketId,
        address_id: u8,
    ) -> Result<(), Errno> {
        stream.allow_join(Rc::clone(&self.stack), Self::native(listener), address_id)
    }

    pub fn connect_multipath(
        &self,
        remote: ([u8; 4], u16),
        port: Option<u16>,
        tos: u8,
        key: u64,
    ) -> Result<(SocketId, Multipath<D>), Errno> {
        let endpoint = (IpAddr::V4(native::Ipv4Addr::new(remote.0)), remote.1);
        let (id, stream) =
            Multipath::connect_bound(Rc::clone(&self.stack), endpoint, key, port, tos)?;
        Ok((Self::ours(id), stream))
    }

    /// Resolve a peer announcement through this interface's live routing table.
    pub fn multipath_destination(
        &self,
        stream: &mut Multipath<D>,
        id: u32,
        remote: ([u8; 4], u16),
    ) -> (([u8; 4], u16), bool) {
        let target = stream
            .peer_endpoint(|ip| {
                let stack = self.stack.borrow();
                let address = native::Ipv4Addr::new(ip);
                stack.ipv4_config().is_some_and(|c| c.addr != address)
                    && stack.routes().lookup(address).is_some()
            })
            .map_or(remote, |(ip, port)| (ip, port.unwrap_or(remote.1)));
        let changed =
            stream.retire_pending_join(id, (IpAddr::V4(native::Ipv4Addr::new(target.0)), target.1));
        (target, changed)
    }

    pub fn join_multipath(
        &self,
        stream: &mut Multipath<D>,
        remote: ([u8; 4], u16),
        id: u8,
        nonce: u32,
        backup: bool,
    ) -> Result<(), Errno> {
        let endpoint = (IpAddr::V4(native::Ipv4Addr::new(remote.0)), remote.1);
        stream.join(Rc::clone(&self.stack), endpoint, id, nonce, backup)
    }
}

impl<D: Device> RavenTcpipBackend<D> {
    /// Inspect native transport storage without reclaiming any records.
    #[cfg(feature = "testutil")]
    #[must_use]
    pub fn transport_usage(&self) -> native::testutil::TransportUsage {
        self.stack.borrow().transport_usage()
    }

    /// Create a native backend over `device` with Ethernet address `mac`.
    ///
    /// Time is a millisecond epoch: `now_ms` is converted directly to C15's
    /// `Instant` and must never decrease.
    pub fn new(device: D, mac: [u8; 6], now_ms: i64) -> Self {
        let seed = u64::from_le_bytes([mac[0], mac[1], mac[2], mac[3], mac[4], 0x5a, 0, 0]);
        let counters = Rc::new(Cell::new(InterfaceCounters::default()));
        let stack = Stack::new(
            CountingDevice::new(device, Rc::clone(&counters)),
            StackConfig {
                hardware_addr: Some(mac),
                ..StackConfig::default()
            },
            seed,
            Instant::from_millis(now_ms),
        );
        Self {
            stack: Rc::new(RefCell::new(stack)),
            counters,
            rx_drops: 0,
            notified_closed: BTreeSet::new(),
            accepted: BTreeSet::new(),
            listeners: BTreeMap::new(),
            udp_ports: BTreeMap::new(),
            udp_remotes: BTreeMap::new(),
            icmp_ids: BTreeMap::new(),
            pending_udp: Vec::new(),
            pending_udp_bytes: 0,
            options: BTreeMap::new(),
        }
    }

    /// A send on a connection the peer already tore down reports `ENOTCONN` (the socket layer's
    /// long-standing contract), while an id the stack never issued stays `EBADF`.
    fn dead_connection_error(&self, s: SocketId, error: Errno) -> Errno {
        if error == Errno::EBADF && self.stack.borrow().socket_info(Self::native(s)).is_ok() {
            Errno::ENOTCONN
        } else {
            error
        }
    }

    fn native(socket: SocketId) -> native::SocketId {
        native::SocketId(socket.0)
    }

    fn ours(socket: native::SocketId) -> SocketId {
        SocketId(socket.0)
    }

    fn listen_with(
        &mut self,
        port: u16,
        backlog: usize,
        reuse_addr: bool,
    ) -> Result<SocketId, Errno> {
        let socket = self
            .stack
            .borrow_mut()
            .tcp_listen_reuse(port, backlog, reuse_addr)
            .map(Self::ours)?;
        self.listeners.insert(port, backlog.max(1));
        let _ = self
            .stack
            .borrow_mut()
            .set_property("tcp.accept_queue_limit", backlog.max(1) as u64);
        Ok(socket)
    }

    fn flush_pending_udp(&mut self) {
        let mut pending = core::mem::take(&mut self.pending_udp);
        let mut again = Vec::new();
        for (socket, data, to) in pending.drain(..) {
            let destination = (IpAddr::V4(native::Ipv4Addr::new(to.0.octets())), to.1);
            match self
                .stack
                .borrow_mut()
                .udp_send_to(Self::native(socket), &data, destination)
            {
                Ok(_) => {
                    self.pending_udp_bytes = self.pending_udp_bytes.saturating_sub(data.len());
                }
                Err(Errno::EAGAIN) => again.push((socket, data, to)),
                Err(_) => {
                    self.pending_udp_bytes = self.pending_udp_bytes.saturating_sub(data.len());
                }
            }
        }
        self.pending_udp = again;
    }

    fn enforce_backlog(&mut self) {
        let listeners: Vec<(u16, usize)> = self
            .listeners
            .iter()
            .map(|(port, backlog)| (*port, *backlog))
            .collect();
        for (port, backlog) in listeners {
            loop {
                let stack = self.stack.borrow();
                let mut pending: Vec<u32> = stack
                    .sockets()
                    .filter(|id| {
                        !self.accepted.contains(&id.0)
                            && stack.socket_is_open(*id)
                            && stack
                                .socket_info(*id)
                                .ok()
                                .is_some_and(|info| info.local.1 == port && info.remote.is_some())
                    })
                    .map(|id| id.0)
                    .collect();
                drop(stack);
                if pending.len() <= backlog {
                    break;
                }
                pending.sort_unstable();
                let Some(victim) = pending.last().copied() else {
                    break;
                };
                if self.abort(SocketId(victim)).is_err() {
                    break;
                }
            }
        }
    }

    /// Release backend metadata after a meta-socket closed its TCP handle.
    pub fn forget_socket(&mut self, s: SocketId) {
        self.accepted.remove(&s.0);
        self.notified_closed.remove(&s.0);
        self.options.retain(|(socket, _), _| *socket != s.0);
        self.udp_ports.remove(&s.0);
        self.udp_remotes.remove(&s.0);
        self.icmp_ids.remove(&s.0);
    }

    fn map_event(event: native::Event) -> Event {
        match event {
            native::Event::Readable(socket) => Event::Readable(Self::ours(socket)),
            native::Event::Writable(socket) => Event::Writable(Self::ours(socket)),
            native::Event::Closed(socket) => Event::Closed(Self::ours(socket)),
            native::Event::Error(socket, error) => Event::Error(
                Self::ours(socket),
                if error == Errno::ECONNRESET {
                    Errno::ECONNREFUSED
                } else {
                    error
                },
            ),
            native::Event::Accepted { listener, conn } => Event::Accepted {
                listener: Self::ours(listener),
                conn: Self::ours(conn),
            },
        }
    }
}

impl<D: Device> StackBackend for RavenTcpipBackend<D> {
    type Device = D;

    fn set_ipv4(&mut self, addr: Ipv4Addr, prefix: u8, gateway: Option<Ipv4Addr>) {
        let _ = self.stack.borrow_mut().set_ipv4(Ipv4Config {
            addr: native::Ipv4Addr::new(addr.octets()),
            prefix_len: prefix,
            gateway: gateway.map(|gateway| native::Ipv4Addr::new(gateway.octets())),
        });
    }

    fn enable_dhcp(&mut self) {
        let _ = self.stack.borrow_mut().dhcp_enable();
    }

    fn try_enable_dhcp(&mut self) -> Result<(), Errno> {
        self.stack.borrow_mut().dhcp_enable()
    }

    fn dhcp_lease(&self) -> Option<crate::DhcpLease> {
        let stack = self.stack.borrow();
        let lease = stack.dhcp_lease()?;
        let timers = stack.dhcp_timers();
        Some(crate::DhcpLease {
            address: Ipv4Addr::from_octets(lease.address.octets()),
            prefix_len: lease.prefix_len,
            router: lease
                .router
                .map(|router| Ipv4Addr::from_octets(router.octets())),
            dns: lease
                .dns
                .iter()
                .map(|server| Ipv4Addr::from_octets(server.octets()))
                .collect(),
            renew_at_ms: timers.map(|timers| timers.renew_at),
            rebind_at_ms: timers.map(|timers| timers.rebind_at),
            expires_at_ms: timers.map(|timers| timers.expires_at),
        })
    }

    fn routes(&self) -> Vec<RouteEntry> {
        self.stack
            .borrow()
            .routes()
            .entries()
            .iter()
            .map(|route| RouteEntry {
                dest: Ipv4Addr::from_octets(canonical_prefix(route.prefix, route.prefix_len)),
                prefix_len: route.prefix_len,
                gateway: route
                    .gateway
                    .map(|gateway| Ipv4Addr::from_octets(gateway.octets())),
                mtu: route.mtu,
            })
            .collect()
    }

    fn add_route(&mut self, route: RouteEntry) -> Result<(), Errno> {
        if route.prefix_len > 32 || route.mtu == 0 {
            return Err(Errno::EINVAL);
        }
        let native_dest = native::Ipv4Addr::new(route.dest.octets());
        self.stack.borrow_mut().routes_mut().add(native::Route {
            prefix: native::Ipv4Addr::new(canonical_prefix(native_dest, route.prefix_len)),
            prefix_len: route.prefix_len,
            gateway: route
                .gateway
                .map(|gateway| native::Ipv4Addr::new(gateway.octets())),
            mtu: route.mtu,
        })
    }

    fn delete_route(&mut self, dest: Ipv4Addr, prefix_len: u8) -> Result<(), Errno> {
        if prefix_len > 32 {
            return Err(Errno::EINVAL);
        }
        let native_dest = native::Ipv4Addr::new(dest.octets());
        if self.stack.borrow_mut().routes_mut().remove(
            native::Ipv4Addr::new(canonical_prefix(native_dest, prefix_len)),
            prefix_len,
        ) {
            Ok(())
        } else {
            Err(Errno::ENOENT)
        }
    }

    fn socket_table(&self) -> Vec<CoreSocket> {
        let stack = self.stack.borrow();
        let local_addr = stack
            .ipv4_config()
            .map(|config| Ipv4Addr::from_octets(config.addr.octets()))
            .unwrap_or(Ipv4Addr::UNSPECIFIED);
        let mut entries = Vec::new();
        for socket in stack.sockets() {
            if let Ok(info) = stack.socket_info(socket) {
                let (transport, state) = if info.state == native::TcpState::Listen {
                    (SocketTransport::Tcp, SocketState::Listen)
                } else {
                    (SocketTransport::Tcp, map_tcp_state(info.state))
                };
                entries.push(CoreSocket {
                    id: Self::ours(socket),
                    transport,
                    state,
                    local: endpoint(info.local),
                    remote: info.remote.and_then(endpoint),
                    rx_queue: info.recv_queue.min(u32::MAX as usize) as u32,
                    tx_queue: info.send_queue.min(u32::MAX as usize) as u32,
                });
            } else if let Some(port) = self.udp_ports.get(&socket.0) {
                entries.push(CoreSocket {
                    id: Self::ours(socket),
                    transport: SocketTransport::Udp,
                    state: SocketState::Udp,
                    local: Some((local_addr, *port)),
                    remote: self.udp_remotes.get(&socket.0).copied(),
                    rx_queue: 0,
                    tx_queue: 0,
                });
            } else if let Some((_, target)) = self.icmp_ids.get(&socket.0) {
                entries.push(CoreSocket {
                    id: Self::ours(socket),
                    transport: SocketTransport::Icmp,
                    state: SocketState::Icmp,
                    local: None,
                    remote: target.map(|target| (target, 0)),
                    rx_queue: 0,
                    tx_queue: 0,
                });
            }
        }
        entries
    }

    fn readiness(&self, s: SocketId) -> Result<crate::Readiness, Errno> {
        self.stack.borrow().readiness(Self::native(s))
    }

    fn interface_counters(&self) -> Option<InterfaceCounters> {
        let mut counters = self.counters.get();
        counters.rx_drops = counters.rx_drops.saturating_add(self.rx_drops);
        Some(counters)
    }

    fn icmp_bind(&mut self, id: u16) -> Result<SocketId, Errno> {
        let socket = self.stack.borrow_mut().icmp_bind_echo(id).map(Self::ours)?;
        self.icmp_ids.insert(socket.0, (id, None));
        Ok(socket)
    }

    fn icmp_echo(
        &mut self,
        s: SocketId,
        to: Ipv4Addr,
        id: u16,
        seq: u16,
        payload: &[u8],
    ) -> Result<(), Errno> {
        let Some((bound, _)) = self.icmp_ids.get(&s.0) else {
            return Err(Errno::EBADF);
        };
        if *bound != id {
            return Err(Errno::EINVAL);
        }
        self.stack.borrow_mut().icmp_echo_request(
            native::Ipv4Addr::new(to.octets()),
            id,
            seq,
            payload,
        )?;
        if let Some(meta) = self.icmp_ids.get_mut(&s.0) {
            meta.1 = Some(to);
        }
        Ok(())
    }

    fn icmp_recv(&mut self, s: SocketId, buf: &mut [u8]) -> Result<usize, Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        self.stack.borrow_mut().recv(Self::native(s), buf)
    }

    fn tcp_listen(&mut self, port: u16, backlog: usize) -> Result<SocketId, Errno> {
        self.listen_with(port, backlog, false)
    }

    fn tcp_listen_reuse(
        &mut self,
        port: u16,
        backlog: usize,
        reuse_addr: bool,
    ) -> Result<SocketId, Errno> {
        self.listen_with(port, backlog, reuse_addr)
    }

    fn tcp_accept(&mut self, listener: SocketId) -> Result<Option<SocketId>, Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(listener)) {
            return Err(Errno::EBADF);
        }
        let accepted = self
            .stack
            .borrow_mut()
            .tcp_accept(Self::native(listener))
            .map(|socket| socket.map(Self::ours))?;
        if let Some(socket) = accepted {
            self.accepted.insert(socket.0);
        }
        Ok(accepted)
    }

    fn tcp_connect(
        &mut self,
        remote: (Ipv4Addr, u16),
        local_port: Option<u16>,
    ) -> Result<SocketId, Errno> {
        let remote = (
            IpAddr::V4(native::Ipv4Addr::new(remote.0.octets())),
            remote.1,
        );
        self.stack
            .borrow_mut()
            .tcp_connect(remote, local_port)
            .map(Self::ours)
    }

    fn tcp_connect_with_tos(
        &mut self,
        remote: (Ipv4Addr, u16),
        local_port: Option<u16>,
        ip_tos: u8,
    ) -> Result<SocketId, Errno> {
        let remote = (
            IpAddr::V4(native::Ipv4Addr::new(remote.0.octets())),
            remote.1,
        );
        self.stack
            .borrow_mut()
            .tcp_connect_with_tos(remote, local_port, ip_tos)
            .map(Self::ours)
    }

    fn send(&mut self, s: SocketId, data: &[u8]) -> Result<usize, Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        let result = self.stack.borrow_mut().send(Self::native(s), data);
        result.map_err(|error| self.dead_connection_error(s, map_wrong_type(error)))
    }

    fn recv(&mut self, s: SocketId, buf: &mut [u8]) -> Result<usize, Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        self.stack
            .borrow_mut()
            .recv(Self::native(s), buf)
            .map_err(map_wrong_type)
    }

    fn shutdown_write(&mut self, s: SocketId) -> Result<(), Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        self.stack
            .borrow_mut()
            .shutdown_write(Self::native(s))
            .map_err(map_wrong_type)
    }

    fn close(&mut self, s: SocketId) -> Result<(), Errno> {
        let listener_port = self
            .stack
            .borrow()
            .socket_info(Self::native(s))
            .ok()
            .and_then(|info| (info.state == native::TcpState::Listen).then_some(info.local.1));
        self.stack.borrow_mut().close(Self::native(s))?;
        if let Some(port) = listener_port {
            self.listeners.remove(&port);
        }
        self.forget_socket(s);
        Ok(())
    }

    fn abort(&mut self, s: SocketId) -> Result<(), Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        self.stack.borrow_mut().abort(Self::native(s))?;
        self.close(s)
    }

    fn tx_idle(&mut self) -> bool {
        self.stack.borrow_mut().tx_idle()
    }

    fn udp_bind(&mut self, port: u16) -> Result<SocketId, Errno> {
        if port == 0 {
            return Err(Errno::EADDRNOTAVAIL);
        }
        let socket = self.stack.borrow_mut().udp_bind(port).map(Self::ours)?;
        self.udp_ports.insert(socket.0, port);
        Ok(socket)
    }

    fn udp_send_to(
        &mut self,
        s: SocketId,
        data: &[u8],
        to: (Ipv4Addr, u16),
    ) -> Result<usize, Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        let destination = (IpAddr::V4(native::Ipv4Addr::new(to.0.octets())), to.1);
        let result = match self
            .stack
            .borrow_mut()
            .udp_send_to(Self::native(s), data, destination)
        {
            Ok(length) => Ok(length),
            Err(Errno::EAGAIN) => {
                if self.pending_udp_bytes.saturating_add(data.len()) > 65_535 {
                    return Err(Errno::EAGAIN);
                }
                self.pending_udp_bytes = self.pending_udp_bytes.saturating_add(data.len());
                self.pending_udp.push((s, data.to_vec(), to));
                Ok(data.len())
            }
            Err(error) => Err(error),
        };
        if result.is_ok() {
            self.udp_remotes.insert(s.0, to);
        }
        result
    }

    fn udp_recv_from(
        &mut self,
        s: SocketId,
        buf: &mut [u8],
    ) -> Result<(usize, (Ipv4Addr, u16)), Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        let (length, (source, port)) = self
            .stack
            .borrow_mut()
            .udp_recv_from(Self::native(s), buf)?;
        let IpAddr::V4(source) = source else {
            return Err(Errno::EAFNOSUPPORT);
        };
        Ok((length, (Ipv4Addr::from_octets(source.octets()), port)))
    }

    fn poll(&mut self, now_ms: i64) -> Vec<Event> {
        let result = self
            .stack
            .borrow_mut()
            .poll_and_reap(Instant::from_millis(now_ms));
        self.rx_drops = self
            .rx_drops
            .saturating_add(u64::try_from(result.dropped).unwrap_or(u64::MAX));
        self.enforce_backlog();
        self.flush_pending_udp();
        let mut stack = self.stack.borrow_mut();
        self.notified_closed
            .retain(|id| stack.socket_is_open(native::SocketId(*id)));
        let mut events: Vec<Event> = stack.take_events().map(Self::map_event).collect();
        events.retain(|event| stack.socket_is_open(Self::native(event_socket(*event))));
        for socket in stack.sockets() {
            if !stack.socket_is_open(socket) || self.notified_closed.contains(&socket.0) {
                continue;
            }
            if let Ok(info) = stack.socket_info(socket)
                && matches!(
                    info.state,
                    native::TcpState::CloseWait
                        | native::TcpState::LastAck
                        | native::TcpState::TimeWait
                        | native::TcpState::Closed
                )
            {
                self.notified_closed.insert(socket.0);
                events.push(Event::Closed(Self::ours(socket)));
            }
        }
        events
    }

    fn next_poll_delay_ms(&mut self, now_ms: i64) -> Option<u64> {
        self.stack
            .borrow_mut()
            .next_poll_delay(Instant::from_millis(now_ms))
            .map(|duration| duration.as_millis())
    }
    fn local_endpoint(&self, s: SocketId) -> Option<(Ipv4Addr, u16)> {
        let info = self.stack.borrow().socket_info(Self::native(s)).ok()?;
        let (address, port) = info.local;
        match address {
            IpAddr::V4(address) => Some((Ipv4Addr::from_octets(address.octets()), port)),
            _ => None,
        }
    }

    fn peer_endpoint(&self, s: SocketId) -> Option<(Ipv4Addr, u16)> {
        let info = self.stack.borrow().socket_info(Self::native(s)).ok()?;
        let (address, port) = info.remote?;
        match address {
            IpAddr::V4(address) => Some((Ipv4Addr::from_octets(address.octets()), port)),
            _ => None,
        }
    }

    fn set_socket_option(&mut self, s: SocketId, option: u32, value: i32) -> Result<(), Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        match option {
            // The native stack has no per-socket bind/buffer knob in this revision; retain the
            // requested values and apply TCP_NODELAY through the stack setter.
            1..=3 => {
                self.options.insert((s.0, option), value);
                Ok(())
            }
            4 => {
                self.stack
                    .borrow_mut()
                    .set_nodelay(Self::native(s), value != 0)?;
                self.options.insert((s.0, option), value);
                Ok(())
            }
            6 => {
                let tos = u8::try_from(value).map_err(|_| Errno::EINVAL)?;
                self.stack.borrow_mut().set_ip_tos(Self::native(s), tos)?;
                self.options.insert((s.0, option), value);
                Ok(())
            }
            7 => {
                let on = value != 0;
                self.stack.borrow_mut().set_keepalive(Self::native(s), on)?;
                self.options.insert((s.0, option), i32::from(on));
                Ok(())
            }
            _ => Err(Errno::EINVAL),
        }
    }

    fn get_socket_option(&self, s: SocketId, option: u32) -> Result<i32, Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        match option {
            1..=4 | 6 | 7 => Ok(*self.options.get(&(s.0, option)).unwrap_or(&0)),
            5 => Ok(0),
            _ => Err(Errno::EINVAL),
        }
    }

    fn take_socket_error(&mut self, s: SocketId) -> Result<i32, Errno> {
        if !self.stack.borrow().socket_is_open(Self::native(s)) {
            return Err(Errno::EBADF);
        }
        let error = self.stack.borrow_mut().take_error(Self::native(s))?;
        Ok(error.map_or(0, |error| i32::try_from(-error.to_ret()).unwrap_or(0)))
    }
}

fn canonical_prefix(address: native::Ipv4Addr, prefix_len: u8) -> [u8; 4] {
    let mut octets = address.octets();
    if prefix_len == 0 {
        return [0; 4];
    }
    if prefix_len < 32 {
        let mask = u32::MAX << (32 - prefix_len);
        let value = u32::from_be_bytes(octets) & mask;
        octets = value.to_be_bytes();
    }
    octets
}

fn endpoint(value: (IpAddr, u16)) -> Option<(Ipv4Addr, u16)> {
    match value.0 {
        IpAddr::V4(address) => Some((Ipv4Addr::from_octets(address.octets()), value.1)),
        _ => None,
    }
}

fn map_tcp_state(state: native::TcpState) -> SocketState {
    match state {
        native::TcpState::Closed => SocketState::Closed,
        native::TcpState::Listen => SocketState::Listen,
        native::TcpState::SynSent => SocketState::SynSent,
        native::TcpState::SynReceived => SocketState::SynReceived,
        native::TcpState::Established => SocketState::Established,
        native::TcpState::FinWait1 => SocketState::FinWait1,
        native::TcpState::FinWait2 => SocketState::FinWait2,
        native::TcpState::CloseWait => SocketState::CloseWait,
        native::TcpState::Closing => SocketState::Closing,
        native::TcpState::LastAck => SocketState::LastAck,
        native::TcpState::TimeWait => SocketState::TimeWait,
    }
}

fn map_wrong_type(error: Errno) -> Errno {
    if error == Errno::ENOTSOCK {
        Errno::ENOTCONN
    } else {
        error
    }
}

fn event_socket(event: Event) -> SocketId {
    match event {
        Event::Readable(socket)
        | Event::Writable(socket)
        | Event::Closed(socket)
        | Event::Error(socket, _) => socket,
        Event::Accepted { listener, .. } => listener,
    }
}
