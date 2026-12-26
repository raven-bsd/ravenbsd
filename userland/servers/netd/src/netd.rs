// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-testable `net:` server state: socket table, file table, typed requests and interface
//! control. The target main wraps this in the K30 scheme server.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::filter::{FilterDevice, FilterLog, FilterPolicy};
use crate::multipath::{Physical, Session};
use crate::network::StaticConfig;
use raven_abi::errno::Errno;
use raven_netcore::{
    CoreSocket, Device, DhcpLease, Event, InterfaceCounters, Ipv4Addr, NetCore, Readiness,
    RouteEntry, SocketId, SocketState, SocketTransport,
};
use raven_proto_fs::{S_IFSOCK, Stat};
use raven_proto_net::{
    CounterInfo, DHCP_TIMER_UNKNOWN, DhcpLeaseInfo, IF_LINK_UP, IF_LOOPBACK, IF_UP, IfName,
    IfaceInfo, IfaceRequest, IfaceResponse, MAX_ICMP_PAYLOAD, ROUTE_GATEWAY, ROUTE_HOST, ROUTE_UP,
    RouteInfo, SOCKET_ICMP, SOCKET_STATE_CLOSE_WAIT, SOCKET_STATE_CLOSED, SOCKET_STATE_CLOSING,
    SOCKET_STATE_ESTABLISHED, SOCKET_STATE_FIN_WAIT_1, SOCKET_STATE_FIN_WAIT_2, SOCKET_STATE_ICMP,
    SOCKET_STATE_LAST_ACK, SOCKET_STATE_LISTEN, SOCKET_STATE_SYN_RECEIVED, SOCKET_STATE_SYN_SENT,
    SOCKET_STATE_TIME_WAIT, SOCKET_STATE_UDP, SOCKET_TCP, SOCKET_UDP, SocketEntry, Transport, path,
    socket::{
        Call, Endpoint, READY_ERROR, READY_HUP, READY_READABLE, READY_WRITABLE, Response, SockOpt,
        SocketRequest,
    },
};

/// Mode reported by `FSTAT` for a socket file.
pub const SOCKET_FILE: u32 = S_IFSOCK | 0o666;

const LOOPBACK_NAME: &str = "lo";
const LOOPBACK_MTU: u16 = 65_535;
const NIC_NAME: &str = "eth0";
const WLAN_NAME: &str = "wlan0";
/// QEMU user-mode (slirp) DNS server; the fixed address is `10.0.2.15/24`, gateway `10.0.2.2`.
const QEMU_USER_DNS: [u8; 4] = [10, 0, 2, 3];
/// Legacy frame rings have no wakeup on packet arrival.
const NIC_POLL_MS: u64 = 10;
/// Bound the recovery delay if a driver notification fails.
const NIC_WATCHDOG_MS: u64 = 250;
const MAX_OPEN_FILES: usize = 256;
const MAX_PENDING_ACCEPTS: usize = 64;

/// Link a file belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interface {
    /// The in-process loopback device.
    Loopback,
    /// The persistent `nic:` frame service.
    Nic,
    /// Independent `wlan:` frame service.
    Wlan,
}

/// One readiness transition with the interface that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetEvent {
    /// Interface whose core produced `event`.
    pub interface: Interface,
    /// Readiness transition.
    pub event: Event,
}

/// How a NIC gets its IPv4 address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NicAddressing {
    /// QEMU user-mode: claim the fixed guest address before DHCP, then let the lease override it.
    QemuUser,
    /// Platform NIC: no address is published until a validated DHCP lease arrives.
    DhcpFirst,
    /// Explicit static address, prefix and gateway; no DHCP client is started.
    Static,
}

/// Static NIC configuration supplied by the target glue after `nic:info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NicConfig {
    /// Device MAC address.
    pub mac: [u8; 6],
    /// Device MTU, excluding the Ethernet header.
    pub mtu: u16,
    /// IPv4 address configured on the NIC.
    pub addr: [u8; 4],
    /// Prefix length.
    pub prefix: u8,
    /// Default gateway.
    pub gateway: Option<[u8; 4]>,
    /// Start the stack's DHCP client on this interface.
    pub dhcp: bool,
    /// QEMU fixed-address mode or platform DHCP-first mode.
    pub addressing: NicAddressing,
}

impl NicConfig {
    /// The QEMU user-mode configuration: `10.0.2.15/24`, gateway `10.0.2.2`, DHCP enabled.
    #[must_use]
    pub const fn qemu(mac: [u8; 6], mtu: u16) -> Self {
        Self {
            mac,
            mtu,
            addr: [10, 0, 2, 15],
            prefix: 24,
            gateway: Some([10, 0, 2, 2]),
            dhcp: true,
            addressing: NicAddressing::QemuUser,
        }
    }

    /// The platform configuration: no address, prefix, gateway or publication until DHCP.
    #[must_use]
    pub const fn platform(mac: [u8; 6], mtu: u16) -> Self {
        Self {
            mac,
            mtu,
            addr: [0; 4],
            prefix: 0,
            gateway: None,
            dhcp: true,
            addressing: NicAddressing::DhcpFirst,
        }
    }

    /// The explicit static configuration: no DHCP, publish immediately.
    #[must_use]
    pub const fn static_config(
        mac: [u8; 6],
        mtu: u16,
        addr: [u8; 4],
        prefix: u8,
        gateway: Option<[u8; 4]>,
    ) -> Self {
        Self {
            mac,
            mtu,
            addr,
            prefix,
            gateway,
            dhcp: false,
            addressing: NicAddressing::Static,
        }
    }

    /// Whether this is the QEMU fixed-address mode.
    #[must_use]
    pub const fn is_qemu_user(self) -> bool {
        matches!(self.addressing, NicAddressing::QemuUser)
    }

    /// Whether the stack should configure an IPv4 address without waiting for DHCP.
    #[must_use]
    pub const fn is_configured(self) -> bool {
        !matches!(self.addressing, NicAddressing::DhcpFirst)
    }
}

/// One ICMP echo reply that matched the NIC gateway.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleasePing {
    /// Gateway that replied.
    pub target: [u8; 4],
    /// Measured round-trip time.
    pub rtt_ms: u32,
}

trait SocketCore {
    fn set_ipv4(&mut self, addr: Ipv4Addr, prefix: u8, gateway: Option<Ipv4Addr>);
    fn dhcp_lease(&self) -> Option<DhcpLease>;
    fn routes(&self) -> Vec<RouteEntry>;
    fn add_route(&mut self, route: RouteEntry) -> Result<(), Errno>;
    fn delete_route(&mut self, dest: Ipv4Addr, prefix_len: u8) -> Result<(), Errno>;
    fn socket_table(&self) -> Vec<CoreSocket>;
    fn readiness(&self, s: SocketId) -> Result<Readiness, Errno>;
    fn interface_counters(&self) -> Option<InterfaceCounters>;
    fn icmp_bind(&mut self, id: u16) -> Result<SocketId, Errno>;
    fn icmp_echo(
        &mut self,
        s: SocketId,
        to: Ipv4Addr,
        id: u16,
        seq: u16,
        payload: &[u8],
    ) -> Result<(), Errno>;
    fn icmp_recv(&mut self, s: SocketId, buf: &mut [u8]) -> Result<usize, Errno>;
    fn tcp_listen_reuse(
        &mut self,
        port: u16,
        backlog: usize,
        reuse_addr: bool,
    ) -> Result<SocketId, Errno>;
    fn tcp_accept(&mut self, listener: SocketId) -> Result<Option<SocketId>, Errno>;
    fn tcp_connect_with_tos(
        &mut self,
        remote: (Ipv4Addr, u16),
        local_port: Option<u16>,
        ip_tos: u8,
    ) -> Result<SocketId, Errno>;
    fn send(&mut self, s: SocketId, data: &[u8]) -> Result<usize, Errno>;
    fn recv(&mut self, s: SocketId, buf: &mut [u8]) -> Result<usize, Errno>;
    fn shutdown_write(&mut self, s: SocketId) -> Result<(), Errno>;
    fn close(&mut self, s: SocketId) -> Result<(), Errno>;
    fn abort(&mut self, s: SocketId) -> Result<(), Errno>;
    fn udp_bind(&mut self, port: u16) -> Result<SocketId, Errno>;
    fn udp_send_to(
        &mut self,
        s: SocketId,
        data: &[u8],
        to: (Ipv4Addr, u16),
    ) -> Result<usize, Errno>;
    fn udp_recv_from(
        &mut self,
        s: SocketId,
        buf: &mut [u8],
    ) -> Result<(usize, (Ipv4Addr, u16)), Errno>;
    fn local_endpoint(&self, s: SocketId) -> Option<(Ipv4Addr, u16)>;
    fn peer_endpoint(&self, s: SocketId) -> Option<(Ipv4Addr, u16)>;
    fn set_socket_option(&mut self, s: SocketId, option: u32, value: i32) -> Result<(), Errno>;
    fn get_socket_option(&self, s: SocketId, option: u32) -> Result<i32, Errno>;
    fn take_socket_error(&mut self, s: SocketId) -> Result<i32, Errno>;
}

impl<D: Device> SocketCore for NetCore<D> {
    fn set_ipv4(&mut self, addr: Ipv4Addr, prefix: u8, gateway: Option<Ipv4Addr>) {
        NetCore::set_ipv4(self, addr, prefix, gateway);
    }

    fn dhcp_lease(&self) -> Option<DhcpLease> {
        NetCore::dhcp_lease(self)
    }

    fn routes(&self) -> Vec<RouteEntry> {
        NetCore::routes(self)
    }

    fn add_route(&mut self, route: RouteEntry) -> Result<(), Errno> {
        NetCore::add_route(self, route)
    }

    fn delete_route(&mut self, dest: Ipv4Addr, prefix_len: u8) -> Result<(), Errno> {
        NetCore::delete_route(self, dest, prefix_len)
    }

    fn socket_table(&self) -> Vec<CoreSocket> {
        NetCore::socket_table(self)
    }

    fn readiness(&self, s: SocketId) -> Result<Readiness, Errno> {
        NetCore::readiness(self, s)
    }

    fn interface_counters(&self) -> Option<InterfaceCounters> {
        NetCore::interface_counters(self)
    }

    fn icmp_bind(&mut self, id: u16) -> Result<SocketId, Errno> {
        NetCore::icmp_bind(self, id)
    }

    fn icmp_echo(
        &mut self,
        s: SocketId,
        to: Ipv4Addr,
        id: u16,
        seq: u16,
        payload: &[u8],
    ) -> Result<(), Errno> {
        NetCore::icmp_echo(self, s, to, id, seq, payload)
    }

    fn icmp_recv(&mut self, s: SocketId, buf: &mut [u8]) -> Result<usize, Errno> {
        NetCore::icmp_recv(self, s, buf)
    }

    fn tcp_listen_reuse(
        &mut self,
        port: u16,
        backlog: usize,
        reuse_addr: bool,
    ) -> Result<SocketId, Errno> {
        NetCore::tcp_listen_reuse(self, port, backlog, reuse_addr)
    }

    fn tcp_accept(&mut self, listener: SocketId) -> Result<Option<SocketId>, Errno> {
        NetCore::tcp_accept(self, listener)
    }

    fn tcp_connect_with_tos(
        &mut self,
        remote: (Ipv4Addr, u16),
        local_port: Option<u16>,
        ip_tos: u8,
    ) -> Result<SocketId, Errno> {
        NetCore::tcp_connect_with_tos(self, remote, local_port, ip_tos)
    }

    fn send(&mut self, s: SocketId, data: &[u8]) -> Result<usize, Errno> {
        NetCore::send(self, s, data)
    }

    fn recv(&mut self, s: SocketId, buf: &mut [u8]) -> Result<usize, Errno> {
        NetCore::recv(self, s, buf)
    }

    fn shutdown_write(&mut self, s: SocketId) -> Result<(), Errno> {
        NetCore::shutdown_write(self, s)
    }

    fn close(&mut self, s: SocketId) -> Result<(), Errno> {
        NetCore::close(self, s)
    }

    fn abort(&mut self, s: SocketId) -> Result<(), Errno> {
        NetCore::abort(self, s)
    }

    fn udp_bind(&mut self, port: u16) -> Result<SocketId, Errno> {
        NetCore::udp_bind(self, port)
    }

    fn udp_send_to(
        &mut self,
        s: SocketId,
        data: &[u8],
        to: (Ipv4Addr, u16),
    ) -> Result<usize, Errno> {
        NetCore::udp_send_to(self, s, data, to)
    }

    fn udp_recv_from(
        &mut self,
        s: SocketId,
        buf: &mut [u8],
    ) -> Result<(usize, (Ipv4Addr, u16)), Errno> {
        NetCore::udp_recv_from(self, s, buf)
    }

    fn local_endpoint(&self, s: SocketId) -> Option<(Ipv4Addr, u16)> {
        NetCore::local_endpoint(self, s)
    }

    fn peer_endpoint(&self, s: SocketId) -> Option<(Ipv4Addr, u16)> {
        NetCore::peer_endpoint(self, s)
    }

    fn set_socket_option(&mut self, s: SocketId, option: u32, value: i32) -> Result<(), Errno> {
        NetCore::set_socket_option(self, s, option, value)
    }

    fn get_socket_option(&self, s: SocketId, option: u32) -> Result<i32, Errno> {
        NetCore::get_socket_option(self, s, option)
    }

    fn take_socket_error(&mut self, s: SocketId) -> Result<i32, Errno> {
        NetCore::take_socket_error(self, s)
    }
}

/// One accepted connection waiting for its client-side file open.
#[derive(Clone, Copy)]
struct Accepted {
    multipath: bool,
    listener_file: u64,
    socket: SocketId,
    local: Endpoint,
    remote: Option<Endpoint>,
    transport: Transport,
    interface: Interface,
    ip_tos: u8,
    keepalive: bool,
}

/// One open scheme file.
enum File {
    Control,
    Socket(SocketFile),
}

struct PendingIcmp {
    target: Endpoint,
    sent_ms: i64,
    deadline_ms: i64,
}

struct IcmpState {
    id: Option<u16>,
    pending: BTreeMap<u16, PendingIcmp>,
}

struct SocketFile {
    session: Option<Box<Session>>,
    paths: Option<raven_mptcp::PathManager>,
    transport: Transport,
    interface: Interface,
    socket: Option<SocketId>,
    /// Every core listener for this file. A wildcard (`0.0.0.0`) bind creates one entry per
    /// available core; every other socket keeps this empty and uses `interface`/`socket`.
    listeners: Vec<(Interface, SocketId)>,
    listener: bool,
    /// Backlog requested by `listen`; reused when a wildcard listener reaches a late NIC.
    listen_backlog: u16,
    path_endpoint: Endpoint,
    local: Endpoint,
    remote: Option<Endpoint>,
    peer: Option<Endpoint>,
    bound: bool,
    read_shutdown: bool,
    write_shutdown: bool,
    reuse_addr: bool,
    rcvbuf: i32,
    sndbuf: i32,
    nodelay: bool,
    ip_tos: u8,
    keepalive: bool,
    icmp: Option<IcmpState>,
}

impl SocketFile {
    fn new(transport: Transport, interface: Interface, path_endpoint: Endpoint) -> Self {
        let icmp = transport == Transport::Icmp;
        Self {
            paths: None,
            session: None,
            transport,
            interface,
            socket: None,
            listeners: Vec::new(),
            listener: false,
            listen_backlog: 0,
            path_endpoint,
            local: if icmp {
                Endpoint::default()
            } else {
                path_endpoint
            },
            remote: icmp.then_some(path_endpoint),
            peer: None,
            bound: false,
            read_shutdown: false,
            write_shutdown: false,
            reuse_addr: false,
            rcvbuf: 64 * 1024,
            sndbuf: 64 * 1024,
            nodelay: false,
            ip_tos: 0,
            keepalive: false,
            icmp: icmp.then(|| IcmpState {
                id: None,
                pending: BTreeMap::new(),
            }),
        }
    }

    fn accepted(accepted: Accepted) -> Self {
        Self {
            paths: accepted.multipath.then(raven_mptcp::PathManager::new),
            session: None,
            transport: accepted.transport,
            interface: accepted.interface,
            socket: Some(accepted.socket),
            listeners: Vec::new(),
            listener: false,
            listen_backlog: 0,
            path_endpoint: accepted.local,
            local: accepted.local,
            remote: accepted.remote,
            peer: None,
            bound: true,
            read_shutdown: false,
            write_shutdown: false,
            reuse_addr: false,
            rcvbuf: 64 * 1024,
            sndbuf: 64 * 1024,
            nodelay: false,
            ip_tos: accepted.ip_tos,
            keepalive: accepted.keepalive,
            icmp: None,
        }
    }

    fn port_for_listen(&self) -> u16 {
        if self.bound {
            self.local.port
        } else {
            self.path_endpoint.port
        }
    }

    /// Every core listener this file owns: the wildcard set when present, otherwise the single
    /// legacy `(interface, socket)` pair.
    fn listener_entries(&self) -> Vec<(Interface, SocketId)> {
        if !self.listeners.is_empty() {
            self.listeners.clone()
        } else if self.listener {
            self.socket
                .map(|id| vec![(self.interface, id)])
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    }
}

struct Control {
    addr: [u8; 4],
    prefix: u8,
    up: bool,
}

struct NicControl {
    addr: [u8; 4],
    prefix: u8,
    gateway: Option<[u8; 4]>,
    up: bool,
}

struct Wlan {
    core: Box<Physical>,
    config: NicConfig,
    control: Option<NicControl>,
    notifications: bool,
    carrier: bool,
}

/// The host-testable `net:` server.
pub struct Netd<D: Device> {
    continuity: crate::continuity::Continuity,
    mptcp_default: bool,
    core: NetCore<FilterDevice<D>>,
    filter_log: FilterLog,
    filter_policy: FilterPolicy,
    nic: Option<Box<Physical>>,
    wired_carrier: bool,
    wlan: Option<Wlan>,
    nic_notifications: bool,
    nic_config: Option<NicConfig>,
    nic_control: Option<NicControl>,
    nic_lease: Option<DhcpLease>,
    nic_dns: Vec<[u8; 4]>,
    wlan_dns: Vec<[u8; 4]>,
    release_ping: Option<ReleasePing>,
    files: BTreeMap<u64, File>,
    /// Open-file reference count per file id. `open`/`accept` starts at one, `dup`/fork adds
    /// one, `close` drops one; the File/socket is released only at zero.
    file_refs: BTreeMap<u64, u32>,
    next_file: u64,
    accepted: BTreeMap<u32, Accepted>,
    next_accept: u32,
    control: Control,
    now_ms: i64,
}

impl<D: Device> Netd<D> {
    /// Create the server over `device` and configure IPv4 loopback.
    #[must_use]
    pub fn new(device: D, mac: [u8; 6], now_ms: i64) -> Self {
        Self::with_filter(device, mac, now_ms, None)
    }

    /// Create the server with a packet-filter policy on the loopback interface.
    #[must_use]
    pub fn with_filter(device: D, mac: [u8; 6], now_ms: i64, policy: Option<FilterPolicy>) -> Self {
        let filter_policy = policy.unwrap_or_else(FilterPolicy::disabled);
        let filter_log = filter_policy.log();
        let mut core = NetCore::new(
            FilterDevice::new(device, Some(filter_policy.clone()), "lo"),
            mac,
            now_ms,
        );
        core.set_ipv4(Ipv4Addr::new(127, 0, 0, 1), 8, None);
        Self {
            continuity: Default::default(),
            core,
            mptcp_default: true,
            filter_log,
            filter_policy,
            nic: None,
            wired_carrier: true,
            wlan: None,
            nic_notifications: false,
            nic_config: None,
            nic_control: None,
            nic_lease: None,
            nic_dns: Vec::new(),
            wlan_dns: Vec::new(),
            release_ping: None,
            files: BTreeMap::new(),
            file_refs: BTreeMap::new(),
            next_file: 1,
            accepted: BTreeMap::new(),
            next_accept: 1,
            control: Control {
                addr: [127, 0, 0, 1],
                prefix: 8,
                up: true,
            },
            now_ms,
        }
    }

    /// Attach the persistent NIC as a second socket core.
    pub fn attach_nic<N: Device + 'static>(&mut self, device: N, config: NicConfig, now_ms: i64) {
        self.attach_nic_with_filter(device, config, now_ms, None);
    }

    /// Register every wildcard listener that predates the NIC core.
    ///
    /// FreeBSD demultiplexes one wildcard PCB across all interfaces. Raven keeps one core per
    /// interface, so a listener created before eth0 exists would otherwise stay loopback-only.
    /// The original `listen` already returned success to the caller, so a late attach has no
    /// error channel; the same port and `SO_REUSEADDR` flag make the NIC registration identical
    /// to the one `listen` would have made had the core been present.
    fn register_late_wildcard_listeners(&mut self, target: Interface) {
        let pending: Vec<(u64, u16, u16, bool, bool)> = self
            .files
            .iter()
            .filter_map(|(file, state)| match state {
                File::Socket(socket)
                    if socket.listener
                        && socket.local.ip == [0, 0, 0, 0]
                        && !socket
                            .listeners
                            .iter()
                            .any(|(interface, _)| *interface == target) =>
                {
                    Some((
                        *file,
                        socket.local.port,
                        socket.listen_backlog,
                        socket.reuse_addr,
                        socket.paths.is_some(),
                    ))
                }
                _ => None,
            })
            .collect();
        for (file, port, backlog, reuse_addr, multipath) in pending {
            if port == 0 {
                continue;
            }
            let created = self.listen_on(target, port, backlog, reuse_addr, multipath);
            if let Ok(id) = created
                && let Some(File::Socket(socket)) = self.files.get_mut(&file)
            {
                socket.listeners.push((target, id));
                if multipath {
                    // A connection may already have been accepted on the
                    // first interface. Match the exact listener file: the
                    // port alone may have been reused after a close.
                    let core = match target {
                        Interface::Nic => self.nic.as_deref(),
                        Interface::Wlan => self.wlan.as_ref().map(|w| w.core.as_ref()),
                        Interface::Loopback => None,
                    };
                    let Some(core) = core else { continue };
                    for entry in self.files.values_mut() {
                        if let File::Socket(child) = entry
                            && child.interface != target
                            && let Some(session) = &mut child.session
                            && session.listener_file == Some(file)
                        {
                            session.allow_join(target, core, id);
                        }
                    }
                }
            }
        }
    }

    /// Attach the NIC with a packet-filter policy on `eth0`.
    pub fn attach_nic_with_filter<N: Device + 'static>(
        &mut self,
        device: N,
        config: NicConfig,
        now_ms: i64,
        policy: Option<FilterPolicy>,
    ) {
        self.nic = Some(self.physical_core(device, config, now_ms, policy, Interface::Nic));
        self.nic_notifications = false;
        self.register_late_wildcard_listeners(Interface::Nic);
        self.nic_config = Some(config);
        self.nic_lease = None;
        self.nic_dns.clear();
        self.nic_control = Self::initial_control(config);
        if config.is_qemu_user() {
            self.set_nic_dns(vec![QEMU_USER_DNS]);
        }
    }

    fn initial_control(config: NicConfig) -> Option<NicControl> {
        config.is_configured().then_some(NicControl {
            addr: config.addr,
            prefix: config.prefix,
            gateway: config.gateway,
            up: true,
        })
    }

    fn physical_core<N: Device + 'static>(
        &self,
        device: N,
        config: NicConfig,
        now_ms: i64,
        policy: Option<FilterPolicy>,
        interface: Interface,
    ) -> Box<Physical> {
        let primary = interface == Interface::Nic;
        let name = if primary { NIC_NAME } else { WLAN_NAME };
        let port = self
            .continuity
            .attach(FilterDevice::new(Box::new(device), policy, name), primary);
        let mut core = Physical::new(Box::new(port), config.mac, now_ms);
        if config.is_configured() {
            core.set_ipv4(
                Ipv4Addr::from_octets(config.addr),
                config.prefix,
                config.gateway.map(Ipv4Addr::from_octets),
            );
        }
        if config.dhcp {
            let result = core.try_enable_dhcp();
            #[cfg(target_os = "none")]
            match result {
                Ok(()) => raven_rt::console_println!("netd: DHCP client enabled"),
                Err(error) => {
                    raven_rt::console_eprintln!("netd: DHCP enable failed: {}", error.description())
                }
            }
            #[cfg(not(target_os = "none"))]
            let _ = result;
        }
        Box::new(core)
    }

    /// Attach an authenticated frame service without replacing the wired stack.
    pub fn attach_wlan<N: Device + 'static>(
        &mut self,
        device: N,
        config: NicConfig,
        now_ms: i64,
        policy: Option<FilterPolicy>,
    ) {
        if self.wlan.is_some() {
            return;
        }
        self.wlan = Some(Wlan {
            core: self.physical_core(device, config, now_ms, policy, Interface::Wlan),
            config,
            control: Self::initial_control(config),
            notifications: false,
            carrier: true,
        });
        self.register_late_wildcard_listeners(Interface::Wlan);
    }

    /// Whether a WLAN ring has been attached, including while DHCP is pending.
    pub fn has_wlan(&self) -> bool {
        self.wlan.is_some()
    }

    /// Enable event-driven polling for this ring only.
    pub fn set_wlan_notifications(&mut self, enabled: bool) {
        if let Some(wlan) = &mut self.wlan {
            wlan.notifications = enabled;
        }
    }

    fn update_continuity(&self) {
        let primary = self.published_nic().filter(|config| {
            self.nic_control.as_ref().is_some_and(|c| c.up)
                && (!config.dhcp
                    || self
                        .nic
                        .as_ref()
                        .and_then(|core| core.dhcp_lease())
                        .is_some_and(|lease| {
                            lease.address.octets() == config.addr
                                && lease.expires_at_ms.is_none_or(|end| end > self.now_ms)
                        }))
        });
        let backup = self.wlan.as_ref().filter(|w| w.carrier).and_then(|w| {
            let c = w.control.as_ref().filter(|c| c.up)?;
            if w.config.dhcp
                && !w.core.dhcp_lease().is_some_and(|lease| {
                    lease.address.octets() == c.addr
                        && lease.expires_at_ms.is_none_or(|end| end > self.now_ms)
                })
            {
                return None;
            }
            Some(NicConfig {
                addr: c.addr,
                prefix: c.prefix,
                gateway: c.gateway,
                ..w.config
            })
        });
        self.continuity
            .update(self.now_ms, primary, backup, self.wired_carrier);
    }

    /// Carrier controls new route selection. Existing sockets keep their core.
    pub fn set_carrier(&mut self, interface: Interface, up: bool) {
        match interface {
            Interface::Loopback => (),
            Interface::Nic => self.wired_carrier = up,
            Interface::Wlan => {
                if let Some(wlan) = &mut self.wlan {
                    wlan.carrier = up;
                }
            }
        }
        self.update_continuity();
    }

    fn local_interface(&self, ip: [u8; 4]) -> Result<Interface, Errno> {
        if ip == self.control.addr {
            Ok(Interface::Loopback)
        } else if self.nic_control.as_ref().is_some_and(|c| c.addr == ip) {
            Ok(Interface::Nic)
        } else if self
            .wlan
            .as_ref()
            .and_then(|w| w.control.as_ref())
            .is_some_and(|c| c.addr == ip)
        {
            Ok(Interface::Wlan)
        } else {
            Err(Errno::EADDRNOTAVAIL)
        }
    }

    fn route_interface(&self, ip: [u8; 4]) -> Interface {
        if ip[0] == 127 {
            return Interface::Loopback;
        }
        let wired = self.nic_control.as_ref().filter(|_| self.wired_carrier);
        let wlan = self
            .wlan
            .as_ref()
            .filter(|w| w.carrier)
            .and_then(|w| w.control.as_ref());
        let mut best = None;
        for (interface, control) in [(Interface::Nic, wired), (Interface::Wlan, wlan)] {
            let Some(control) = control.filter(|c| c.up) else {
                continue;
            };
            let common =
                (u32::from_be_bytes(ip) ^ u32::from_be_bytes(control.addr)).leading_zeros();
            let score = if ip == control.addr {
                34
            } else if common >= u32::from(control.prefix) {
                1 + control.prefix
            } else if control.gateway.is_some() {
                1
            } else {
                continue;
            };
            if best.is_none_or(|(current, _)| score > current) {
                best = Some((score, interface));
            }
        }
        best.map_or(Interface::Loopback, |(_, interface)| interface)
    }

    /// Keep the configured DNS list for resolvd and publish a synthetic lease in static or
    /// QEMU fixed-address mode.
    pub fn set_nic_dns(&mut self, dns: Vec<[u8; 4]>) {
        self.nic_dns = dns;
        self.nic_lease = self.static_lease();
    }

    /// Keep the configured static WLAN DNS list for resolvd.
    pub fn set_wlan_dns(&mut self, dns: Vec<[u8; 4]>) {
        self.wlan_dns = dns;
    }

    /// Apply the static parameters after a late configuration read.
    ///
    /// The boot path reads the drop-in before attaching the NIC. This method exists for a
    /// configuration that arrives after a default attach: it replaces the published address
    /// and publishes the DNS list without restarting the stack.
    pub fn apply_static(&mut self, config: &StaticConfig) {
        let Some(nic_config) = self.nic_config else {
            return;
        };
        let updated = NicConfig::static_config(
            nic_config.mac,
            nic_config.mtu,
            config.addr,
            config.prefix,
            config.gateway,
        );
        self.nic_config = Some(updated);
        self.nic_control = Some(NicControl {
            addr: config.addr,
            prefix: config.prefix,
            gateway: config.gateway,
            up: true,
        });
        self.core_mut(Interface::Nic).set_ipv4(
            Ipv4Addr::from_octets(config.addr),
            config.prefix,
            config.gateway.map(Ipv4Addr::from_octets),
        );
        self.set_nic_dns(config.dns.clone());
    }

    /// Whether a NIC core is attached.
    #[must_use]
    pub fn has_nic(&self) -> bool {
        self.nic.is_some()
    }

    /// Static NIC configuration, when attached.
    #[must_use]
    pub fn nic_config(&self) -> Option<NicConfig> {
        self.nic_config
    }

    /// The published NIC address, or `None` before a platform DHCP lease is validated.
    #[must_use]
    pub fn published_nic(&self) -> Option<NicConfig> {
        let control = self.nic_control.as_ref()?;
        let mut config = self.nic_config?;
        config.addr = control.addr;
        config.prefix = control.prefix;
        config.gateway = control.gateway;
        Some(config)
    }

    /// The live NIC DHCP lease, if the stack has one or a static/platform lease was applied.
    #[must_use]
    pub fn dhcp_lease(&self) -> Option<DhcpLease> {
        self.nic
            .as_ref()
            .and_then(|nic| nic.dhcp_lease())
            .or_else(|| self.nic_lease.clone())
    }

    fn lease_for(&self, interface: Interface) -> Option<DhcpLease> {
        match interface {
            Interface::Nic => self.dhcp_lease(),
            Interface::Wlan => {
                if let Some(lease) = self.core_ref(Interface::Wlan).dhcp_lease() {
                    return Some(lease);
                }
                let wlan = self.wlan.as_ref()?;
                if !matches!(wlan.config.addressing, NicAddressing::Static) {
                    return None;
                }
                let control = wlan.control.as_ref()?;
                Some(DhcpLease {
                    address: Ipv4Addr::from_octets(control.addr),
                    prefix_len: control.prefix,
                    router: control.gateway.map(Ipv4Addr::from_octets),
                    dns: self
                        .wlan_dns
                        .iter()
                        .map(|server| Ipv4Addr::from_octets(*server))
                        .collect(),
                    renew_at_ms: None,
                    rebind_at_ms: None,
                    expires_at_ms: None,
                })
            }
            Interface::Loopback => None,
        }
    }

    fn static_lease(&self) -> Option<DhcpLease> {
        let config = self.nic_config?;
        if !matches!(
            config.addressing,
            NicAddressing::Static | NicAddressing::QemuUser
        ) {
            return None;
        }
        let control = self.nic_control.as_ref()?;
        Some(DhcpLease {
            address: Ipv4Addr::from_octets(control.addr),
            prefix_len: control.prefix,
            router: control.gateway.map(Ipv4Addr::from_octets),
            dns: self
                .nic_dns
                .iter()
                .map(|server| Ipv4Addr::from_octets(*server))
                .collect(),
            renew_at_ms: None,
            rebind_at_ms: None,
            expires_at_ms: None,
        })
    }

    /// Apply one validated platform DHCP lease and publish `eth0`.
    ///
    /// Returns `false` for a QEMU-mode interface, a malformed lease or an already published
    /// address.
    pub fn apply_nic_lease(&mut self, lease: &DhcpLease) -> bool {
        let Some(mut config) = self.nic_config else {
            return false;
        };
        if config.is_qemu_user() || self.nic_control.is_some() {
            return false;
        }
        let Some(control) = lease_control(lease) else {
            return false;
        };
        config.addr = control.addr;
        config.prefix = control.prefix;
        config.gateway = control.gateway;
        self.nic_config = Some(config);
        self.nic_control = Some(control);
        self.nic_lease = Some(lease.clone());
        true
    }

    /// Take the latest gateway ICMP reply for the GENET release gate, if any.
    #[must_use]
    pub fn take_release_ping(&mut self) -> Option<ReleasePing> {
        self.release_ping.take()
    }

    fn record_release_ping(&mut self, interface: Interface, source: [u8; 4], rtt_ms: u32) {
        if interface != Interface::Nic {
            return;
        }
        let gateway = self
            .nic_control
            .as_ref()
            .and_then(|control| control.gateway);
        if gateway == Some(source) {
            self.release_ping = Some(ReleasePing {
                target: source,
                rtt_ms,
            });
        }
    }

    /// Reset and close every live TCP session before shutdown.
    ///
    /// Established connections receive a RST through the stack's abort path; listeners close
    /// without accepting another connection. The count is the number of TCP sockets handled.
    pub fn quiesce_connections(&mut self) -> usize {
        let mut handled = 0usize;
        for interface in self.interfaces() {
            let sockets = self.core_ref(interface).socket_table();
            for socket in sockets {
                if socket.transport != SocketTransport::Tcp {
                    continue;
                }
                let result = if socket.state == SocketState::Listen {
                    self.core_mut(interface).close(socket.id)
                } else {
                    self.core_mut(interface).abort(socket.id)
                };
                if result.is_ok() {
                    handled = handled.saturating_add(1);
                }
            }
        }
        self.accepted.clear();
        handled
    }

    /// Whether every transmitted frame has been consumed by the attached devices.
    pub fn tx_idle(&mut self) -> bool {
        if !self.core.tx_idle() {
            return false;
        }
        self.nic.as_mut().is_none_or(|nic| nic.tx_idle())
            && self.wlan.as_mut().is_none_or(|w| w.core.tx_idle())
    }

    /// Timestamp requests after the event queue wait, before scheme dispatch.
    pub fn begin_dispatch(&mut self, now_ms: i64) {
        self.now_ms = now_ms;
    }

    /// Drive both stacks and return readiness transitions.
    pub fn poll(&mut self, now_ms: i64) -> Vec<NetEvent> {
        self.now_ms = now_ms;
        self.update_continuity();
        let mut events: Vec<NetEvent> = self
            .core
            .poll(now_ms)
            .into_iter()
            .map(|event| NetEvent {
                interface: Interface::Loopback,
                event,
            })
            .collect();
        if let Some(nic) = self.nic.as_mut() {
            events.extend(nic.poll(now_ms).into_iter().map(|event| NetEvent {
                interface: Interface::Nic,
                event,
            }));
        }
        if let Some(lease) = self.nic.as_ref().and_then(|nic| nic.dhcp_lease()) {
            let _ = self.apply_nic_lease(&lease);
        }
        if let Some(wlan) = self.wlan.as_mut() {
            events.extend(wlan.core.poll(now_ms).into_iter().map(|event| NetEvent {
                interface: Interface::Wlan,
                event,
            }));
            if !wlan.config.is_configured() {
                let mut control = wlan.core.dhcp_lease().as_ref().and_then(lease_control);
                if let (Some(new), Some(old)) = (&mut control, &wlan.control) {
                    new.up = old.up;
                }
                wlan.control = control;
            }
        }
        let wired = self
            .nic
            .as_deref()
            .zip(self.nic_control.as_ref())
            .filter(|(_, ctrl)| ctrl.up && self.wired_carrier)
            .map(|(core, c)| (core, c.addr));
        let wireless = self.wlan.as_ref().filter(|w| w.carrier).and_then(|w| {
            w.control
                .as_ref()
                .filter(|ctrl| ctrl.up)
                .map(|c| (w.core.as_ref(), c.addr))
        });
        for file in self.files.values_mut() {
            let File::Socket(socket) = file else { continue };
            let (Some(session), Some(paths), Some(peer)) =
                (&mut socket.session, &socket.paths, socket.remote)
            else {
                continue;
            };
            let available = [(Interface::Nic, wired), (Interface::Wlan, wireless)];
            let before = session.stream.readiness();
            session.service(now_ms, &available, (peer.ip, peer.port), paths);
            let after = session.stream.readiness();
            if before != after
                && let Some(id) = socket.socket
            {
                let event = if after.hup {
                    Event::Closed(id)
                } else if after.readable {
                    Event::Readable(id)
                } else {
                    Event::Writable(id)
                };
                events.push(NetEvent {
                    interface: socket.interface,
                    event,
                });
            }
            if session.stream.is_fallback() {
                // The original core owns this ordinary socket for its lifetime.
                socket.session = None;
            }
        }
        events
    }

    /// Set whether the current NIC can wake the event loop on ring progress.
    pub fn set_nic_notifications(&mut self, enabled: bool) {
        self.nic_notifications = enabled;
    }

    /// Time until the next stack poll, in milliseconds.
    pub fn next_poll_delay_ms(&mut self, now_ms: i64) -> Option<u64> {
        if self.continuity.pending() {
            return Some(0);
        }
        let mut delay = self.core.next_poll_delay_ms(now_ms);
        for (nic, notifications) in [
            self.nic.as_mut().map(|core| (core, self.nic_notifications)),
            self.wlan.as_mut().map(|w| (&mut w.core, w.notifications)),
        ]
        .into_iter()
        .flatten()
        {
            let nic_delay = nic.next_poll_delay_ms(now_ms);
            delay = match (delay, nic_delay) {
                (Some(left), Some(right)) => Some(left.min(right)),
                (Some(value), None) | (None, Some(value)) => Some(value),
                (None, None) => None,
            };
            let limit = if notifications {
                NIC_WATCHDOG_MS
            } else {
                NIC_POLL_MS
            };
            delay = Some(delay.unwrap_or(limit).min(limit));
        }
        delay
    }

    fn core_mut(&mut self, interface: Interface) -> &mut dyn SocketCore {
        match interface {
            Interface::Loopback => &mut self.core,
            Interface::Wlan => self.wlan.as_mut().expect("attached WLAN").core.as_mut(),
            Interface::Nic => self
                .nic
                .as_mut()
                .expect("NIC interface requires an attached NIC core")
                .as_mut(),
        }
    }

    fn core_ref(&self, interface: Interface) -> &dyn SocketCore {
        match interface {
            Interface::Loopback => &self.core,
            Interface::Wlan => self.wlan.as_ref().expect("attached WLAN").core.as_ref(),
            Interface::Nic => self
                .nic
                .as_ref()
                .expect("NIC interface requires an attached NIC core")
                .as_ref(),
        }
    }

    /// Take the pending packet-filter log lines from every interface.
    pub fn take_filter_log(&mut self) -> Vec<String> {
        core::mem::take(&mut *self.filter_log.borrow_mut())
    }

    /// Replace the active filter ruleset from text without restarting the network stack.
    ///
    /// Parsing is atomic: invalid text leaves the active ruleset unchanged.
    ///
    /// # Errors
    ///
    /// Returns the filter parser error text.
    pub fn reload_firewall_rules(&mut self, text: &str) -> Result<(), String> {
        self.filter_policy.replace_from_text(text)
    }

    /// Number of open socket files (control files are excluded).
    #[must_use]
    pub fn socket_files(&self) -> usize {
        self.files
            .values()
            .filter(|file| matches!(file, File::Socket(_)))
            .count()
    }

    /// Number of accepted connections waiting for an `net:accept/<id>` open.
    #[must_use]
    pub fn pending_accepts(&self) -> usize {
        self.accepted.len()
    }

    /// Socket id behind one open file, if it is a socket file with a live socket.
    #[must_use]
    pub fn socket_id(&self, file: u64) -> Option<SocketId> {
        match self.files.get(&file)? {
            File::Control => None,
            File::Socket(socket) => socket.socket,
        }
    }

    /// Interface behind one open socket file.
    #[must_use]
    pub fn socket_interface(&self, file: u64) -> Option<Interface> {
        match self.files.get(&file)? {
            File::Control => None,
            File::Socket(socket) => Some(socket.interface),
        }
    }

    /// Open files currently attached to `socket` on `interface`.
    #[must_use]
    pub fn files_for_socket(&self, interface: Interface, socket: SocketId) -> Vec<u64> {
        self.files
            .iter()
            .filter_map(|(file, state)| match state {
                File::Socket(state)
                    if (state.socket == Some(socket) && state.interface == interface)
                        || state
                            .session
                            .as_ref()
                            .is_some_and(|s| s.owns(interface, socket))
                        || state.listeners.iter().any(|(core_interface, id)| {
                            *core_interface == interface && *id == socket
                        }) =>
                {
                    Some(*file)
                }
                _ => None,
            })
            .collect()
    }

    /// Select automatic negotiation for newly opened TCP sockets.
    pub fn set_mptcp_default(&mut self, enabled: bool) {
        self.mptcp_default = enabled;
    }

    /// Open `path` and return its server file id.
    pub fn open(&mut self, path: &str) -> Result<u64, Errno> {
        if self.files.len() >= MAX_OPEN_FILES {
            return Err(Errno::EMFILE);
        }
        let file = if path == "net:" {
            File::Control
        } else if path == "net:mptcp" {
            let mut socket =
                SocketFile::new(Transport::Tcp, Interface::Loopback, Endpoint::default());
            socket.paths = Some(raven_mptcp::PathManager::new());
            File::Socket(socket)
        } else if let Some(id) = path::parse_accepted(path) {
            let accepted = self.accepted.remove(&id).ok_or(Errno::ENOENT)?;
            let mut socket = SocketFile::accepted(accepted);
            if accepted.multipath && accepted.interface != Interface::Loopback {
                let result = self
                    .physical(accepted.interface)?
                    .backend()
                    .accepted_multipath(accepted.socket);
                match result {
                    Ok(Some(stream)) => {
                        let mut session = Session::new(
                            stream,
                            accepted.interface,
                            Some(accepted.listener_file),
                            false,
                        );
                        // Resolve when opening the accepted file: another
                        // interface may have appeared since accept().
                        if let Some(File::Socket(parent)) = self.files.get(&accepted.listener_file)
                        {
                            for (interface, listener) in parent.listener_entries() {
                                if interface != accepted.interface
                                    && let Ok(core) = self.physical(interface)
                                {
                                    session.allow_join(interface, core, listener);
                                }
                            }
                        }
                        socket.session = Some(Box::new(session));
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let _ = self.core_mut(accepted.interface).close(accepted.socket);
                        return Err(error);
                    }
                }
            }
            File::Socket(socket)
        } else if path.starts_with(path::ACCEPT_PREFIX) {
            return Err(Errno::EINVAL);
        } else {
            let parsed = path::parse(path).map_err(|_| Errno::EINVAL)?;
            let endpoint = parsed.endpoint.ok_or(Errno::EINVAL)?;
            let interface = self.route_interface(endpoint.ip);
            let mut socket = SocketFile::new(parsed.transport, interface, endpoint);
            if parsed.transport == Transport::Tcp && self.mptcp_default {
                socket.paths = Some(raven_mptcp::PathManager::new());
            }
            File::Socket(socket)
        };
        let id = self.next_file;
        self.next_file = self.next_file.checked_add(1).ok_or(Errno::ENFILE)?;
        self.files.insert(id, file);
        self.file_refs.insert(id, 1);
        Ok(id)
    }

    /// Read stream bytes or one datagram from `file`.
    pub fn read(&mut self, file: u64, _offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        let (interface, transport, id, read_shutdown) = match self.files.get(&file) {
            Some(File::Socket(socket)) => (
                socket.interface,
                socket.transport,
                socket.socket,
                socket.read_shutdown,
            ),
            Some(File::Control) => return Err(Errno::EINVAL),
            None => return Err(Errno::EBADF),
        };
        if read_shutdown {
            return Ok(0);
        }
        if let Some(File::Socket(socket)) = self.files.get_mut(&file)
            && let Some(session) = &mut socket.session
        {
            return session.stream.recv(buffer);
        }
        let id = id.ok_or(Errno::ENOTCONN)?;
        match transport {
            Transport::Tcp => self.core_mut(interface).recv(id, buffer),
            Transport::Udp => self
                .core_mut(interface)
                .udp_recv_from(id, buffer)
                .map(|(len, _)| len),
            Transport::Icmp | Transport::Control => Err(Errno::EINVAL),
        }
    }

    /// Write stream bytes or one datagram to `file`.
    pub fn write(&mut self, file: u64, _offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
        let (interface, transport, id, peer, write_shutdown) = match self.files.get(&file) {
            Some(File::Socket(socket)) => (
                socket.interface,
                socket.transport,
                socket.socket,
                socket.peer,
                socket.write_shutdown,
            ),
            Some(File::Control) => return Err(Errno::EINVAL),
            None => return Err(Errno::EBADF),
        };
        if write_shutdown {
            return Err(Errno::EPIPE);
        }
        if let Some(File::Socket(socket)) = self.files.get_mut(&file)
            && let Some(session) = &mut socket.session
        {
            return session.stream.send(buffer);
        }
        let id = id.ok_or(Errno::ENOTCONN)?;
        match transport {
            // POSIX write on a connection whose peer has fully closed is EPIPE, not the
            // core's internal not-connected state; the SSH session close path depends on it.
            Transport::Tcp => match self.core_mut(interface).send(id, buffer) {
                Err(Errno::ENOTCONN) => Err(Errno::EPIPE),
                other => other,
            },
            Transport::Udp => {
                let to = peer.ok_or(Errno::EADDRNOTAVAIL)?;
                self.core_mut(interface).udp_send_to(
                    id,
                    buffer,
                    (Ipv4Addr::from_octets(to.ip), to.port),
                )
            }
            Transport::Icmp | Transport::Control => Err(Errno::EINVAL),
        }
    }

    /// Handle one typed `CALL` request on `file`.
    ///
    /// Socket requests use [`SocketRequest`]; the control file uses [`IfaceRequest`]. Operation
    /// failures are encoded as [`Response::Err`] / [`IfaceResponse::Err`] in `response`; a malformed
    /// request is the scheme errno `EINVAL`.
    pub fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
        let kind = match self.files.get(&file).ok_or(Errno::EBADF)? {
            File::Control => 0u8,
            File::Socket(_) => 1u8,
        };
        if kind == 0 {
            return self.control_call(request, response);
        }
        if let [1, 0, 4, 0, op @ 12..=16, 0, payload @ ..] = request {
            let Some(File::Socket(socket)) = self.files.get_mut(&file) else {
                return Err(Errno::EBADF);
            };
            return crate::multipath::control(
                socket.paths.as_mut(),
                socket.session.as_deref_mut(),
                *op,
                payload,
                response,
            );
        }
        let request = SocketRequest::decode(request).map_err(|_| Errno::EINVAL)?;
        match request {
            SocketRequest::Open { .. } => self.write_socket_error(response, Errno::EINVAL),
            SocketRequest::Read { len } => self.typed_read(file, len, response),
            SocketRequest::Write { data, to } => {
                self.typed_write(file, data, to.as_ref().copied(), response)
            }
            SocketRequest::Call(call) => self.socket_call(file, call, response),
            SocketRequest::IcmpEcho {
                id,
                seq,
                timeout_ms,
                data,
            } => self.icmp_echo(file, id, seq, timeout_ms, data, response),
        }
    }

    /// Drop one reference to `file`; return `true` when this was the last one.
    ///
    /// The File, its core socket and its readiness event stay alive while any descriptor,
    /// including a fork-inherited one, still names the file.
    pub fn close(&mut self, file: u64) -> Result<bool, Errno> {
        let refs = self.file_refs.get_mut(&file).ok_or(Errno::EBADF)?;
        if *refs > 1 {
            *refs -= 1;
            return Ok(false);
        }
        self.file_refs.remove(&file);
        let file = self.files.remove(&file).ok_or(Errno::EBADF)?;
        if let File::Socket(socket) = file {
            if let Some(mut session) = socket.session {
                let _ = session.stream.close();
                if let Some(id) = socket.socket {
                    self.physical(socket.interface)?
                        .backend_mut()
                        .forget_socket(id);
                }
                return Ok(true);
            }
            if socket.listeners.is_empty() {
                if let Some(id) = socket.socket {
                    let _ = self.core_mut(socket.interface).close(id);
                }
            } else {
                for (interface, id) in socket.listeners {
                    let _ = self.core_mut(interface).close(id);
                }
            }
        }
        Ok(true)
    }

    /// Account for a duplicate/fork-inherited reference to `file`.
    pub fn dup(&mut self, file: u64) -> Result<u64, Errno> {
        let refs = self.file_refs.get_mut(&file).ok_or(Errno::EBADF)?;
        *refs = refs.checked_add(1).ok_or(Errno::EMFILE)?;
        Ok(file)
    }

    /// `FSTAT` record for a socket or control file.
    pub fn fstat(&mut self, file: u64) -> Result<Stat, Errno> {
        self.files.get(&file).ok_or(Errno::EBADF)?;
        Ok(Stat {
            ino: file,
            size: 0,
            blocks: 0,
            mode: SOCKET_FILE,
            nlink: 1,
            ..Stat::default()
        })
    }

    fn icmp_echo(
        &mut self,
        file: u64,
        id: u16,
        seq: u16,
        timeout_ms: u32,
        data: &[u8],
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        if data.len() > MAX_ICMP_PAYLOAD {
            return self.write_socket_error(response, Errno::EINVAL);
        }
        let (interface, transport, target, socket, bound, seq_pending) =
            match self.files.get(&file).ok_or(Errno::EBADF)? {
                File::Control => return Err(Errno::EINVAL),
                File::Socket(socket) => (
                    socket.interface,
                    socket.transport,
                    socket.path_endpoint,
                    socket.socket,
                    socket.icmp.as_ref().and_then(|icmp| icmp.id),
                    socket
                        .icmp
                        .as_ref()
                        .is_some_and(|icmp| icmp.pending.contains_key(&seq)),
                ),
            };
        if transport != Transport::Icmp {
            return self.write_socket_error(response, Errno::EINVAL);
        }
        if bound.is_some_and(|bound| bound != id) {
            return self.write_socket_error(response, Errno::EINVAL);
        }
        if seq_pending {
            return self.write_socket_error(response, Errno::EBUSY);
        }
        let socket = match socket {
            Some(socket) => socket,
            None => {
                let socket = self.core_mut(interface).icmp_bind(id)?;
                let Some(File::Socket(state)) = self.files.get_mut(&file) else {
                    return Err(Errno::EBADF);
                };
                state.socket = Some(socket);
                if let Some(icmp) = state.icmp.as_mut() {
                    icmp.id = Some(id);
                }
                socket
            }
        };
        let mut payload = [0u8; MAX_ICMP_PAYLOAD + 4];
        payload[0..2].copy_from_slice(&[0x52, 0x42]);
        payload[2..4].copy_from_slice(&seq.to_be_bytes());
        payload[4..4 + data.len()].copy_from_slice(data);
        let length = 4 + data.len();
        self.core_mut(interface).icmp_echo(
            socket,
            Ipv4Addr::from_octets(target.ip),
            id,
            seq,
            &payload[..length],
        )?;
        let Some(File::Socket(state)) = self.files.get_mut(&file) else {
            return Err(Errno::EBADF);
        };
        if let Some(icmp) = state.icmp.as_mut() {
            icmp.pending.insert(
                seq,
                PendingIcmp {
                    target,
                    sent_ms: self.now_ms,
                    deadline_ms: self.now_ms.saturating_add(i64::from(timeout_ms)),
                },
            );
        }
        self.write_response(response, &Response::Ok)
    }

    fn typed_read_icmp(
        &mut self,
        file: u64,
        len: u32,
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        const HEADER_LEN: usize = 22;
        if len as usize > MAX_ICMP_PAYLOAD {
            return self.write_socket_error(response, Errno::EINVAL);
        }
        let (interface, socket, deadline) = {
            let Some(File::Socket(state)) = self.files.get(&file) else {
                return Err(Errno::EBADF);
            };
            if state.transport != Transport::Icmp {
                return Err(Errno::EINVAL);
            }
            (
                state.interface,
                state.socket.ok_or(Errno::ENOTCONN)?,
                state.icmp.as_ref().and_then(|icmp| {
                    icmp.pending
                        .values()
                        .map(|pending| pending.deadline_ms)
                        .min()
                }),
            )
        };
        let mut raw = [0u8; MAX_ICMP_PAYLOAD + 4];
        match self.core_mut(interface).icmp_recv(socket, &mut raw) {
            Ok(length) if length >= 4 && raw[0..2] == [0x52, 0x42] => {
                let seq = u16::from_be_bytes([raw[2], raw[3]]);
                let payload_len = length - 4;
                if payload_len > len as usize {
                    return self.write_socket_error(response, Errno::E2BIG);
                }
                let (source, sent_ms, id) = {
                    let Some(File::Socket(state)) = self.files.get_mut(&file) else {
                        return Err(Errno::EBADF);
                    };
                    let Some(icmp) = state.icmp.as_mut() else {
                        return Err(Errno::EINVAL);
                    };
                    let Some(pending) = icmp.pending.remove(&seq) else {
                        return self.write_socket_error(response, Errno::EAGAIN);
                    };
                    (pending.target, pending.sent_ms, icmp.id.unwrap_or(0))
                };
                let rtt_ms = u32::try_from(self.now_ms.saturating_sub(sent_ms)).unwrap_or(u32::MAX);
                self.record_release_ping(interface, source.ip, rtt_ms);
                let header = Response::Icmp {
                    source,
                    id,
                    seq,
                    rtt_ms,
                    len: payload_len as u16,
                };
                header
                    .encode(response.get_mut(..HEADER_LEN).ok_or(Errno::E2BIG)?)
                    .map_err(|_| Errno::E2BIG)?;
                response
                    .get_mut(HEADER_LEN..HEADER_LEN + payload_len)
                    .ok_or(Errno::E2BIG)?
                    .copy_from_slice(&raw[4..length]);
                Ok(HEADER_LEN + payload_len)
            }
            Ok(_) => self.write_socket_error(response, Errno::EAGAIN),
            Err(Errno::EAGAIN) => {
                let now = self.now_ms;
                let Some(File::Socket(state)) = self.files.get_mut(&file) else {
                    return Err(Errno::EBADF);
                };
                if let Some(icmp) = state.icmp.as_mut()
                    && deadline.is_some_and(|deadline| now >= deadline)
                {
                    icmp.pending.retain(|_, pending| pending.deadline_ms > now);
                    return self.write_socket_error(response, Errno::ETIMEDOUT);
                }
                self.write_socket_error(response, Errno::EAGAIN)
            }
            Err(error) => self.write_socket_error(response, error),
        }
    }

    fn typed_read(&mut self, file: u64, len: u32, response: &mut [u8]) -> Result<usize, Errno> {
        if len as usize > raven_proto_net::MAX_DATAGRAM {
            return self.write_socket_error(response, Errno::EINVAL);
        }
        let (interface, transport, socket, read_shutdown) = match self.files.get(&file) {
            Some(File::Socket(socket)) => (
                socket.interface,
                socket.transport,
                socket.socket,
                socket.read_shutdown,
            ),
            Some(File::Control) => return Err(Errno::EINVAL),
            None => return Err(Errno::EBADF),
        };
        if read_shutdown {
            let header = Response::Read {
                len: 0,
                from: (transport == Transport::Udp).then_some(Endpoint::default()),
            };
            return self.write_response(response, &header);
        }
        if transport == Transport::Icmp {
            return self.typed_read_icmp(file, len, response);
        }
        let header_len: usize = if transport == Transport::Udp { 17 } else { 11 };
        let wanted = len as usize;
        let payload_end = header_len.checked_add(wanted).ok_or(Errno::E2BIG)?;
        if response.len() < payload_end {
            return self.write_socket_error(response, Errno::E2BIG);
        }
        let id = socket.ok_or(Errno::ENOTCONN)?;
        let payload = &mut response[header_len..payload_end];
        let (read, from) = match transport {
            Transport::Tcp => (self.read(file, 0, payload), None),
            Transport::Udp => {
                let result = self.core_mut(interface).udp_recv_from(id, payload);
                match result {
                    Ok((read, (ip, port))) => (
                        Ok(read),
                        Some(Endpoint {
                            ip: ip.octets(),
                            port,
                        }),
                    ),
                    Err(error) => (Err(error), None),
                }
            }
            Transport::Icmp => return Err(Errno::EINVAL),
            Transport::Control => return Err(Errno::EINVAL),
        };
        let read = match read {
            Ok(read) => read,
            Err(error) => return self.write_socket_error(response, error),
        };
        let header = Response::Read {
            len: read as u32,
            from,
        };
        header
            .encode(&mut response[..header_len])
            .map_err(|_| Errno::E2BIG)?;
        Ok(header_len + read)
    }

    fn typed_write(
        &mut self,
        file: u64,
        data: &[u8],
        to: Option<Endpoint>,
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        let (interface, transport, socket, peer, write_shutdown) = match self.files.get(&file) {
            Some(File::Socket(socket)) => (
                socket.interface,
                socket.transport,
                socket.socket,
                socket.peer,
                socket.write_shutdown,
            ),
            Some(File::Control) => return Err(Errno::EINVAL),
            None => return Err(Errno::EBADF),
        };
        if write_shutdown {
            return self.write_socket_error(response, Errno::EPIPE);
        }
        let id = socket.ok_or(Errno::ENOTCONN)?;
        let result = match transport {
            Transport::Tcp => self.write(file, 0, data),
            Transport::Udp => {
                let endpoint = to.or(peer).ok_or(Errno::EADDRNOTAVAIL)?;
                self.core_mut(interface).udp_send_to(
                    id,
                    data,
                    (Ipv4Addr::from_octets(endpoint.ip), endpoint.port),
                )
            }
            Transport::Icmp | Transport::Control => Err(Errno::EINVAL),
        };
        match result {
            Ok(len) => self.write_response(response, &Response::Write { len: len as u32 }),
            Err(error) => self.write_socket_error(response, error),
        }
    }

    fn socket_call(&mut self, file: u64, call: Call, response: &mut [u8]) -> Result<usize, Errno> {
        let result = match call {
            Call::Bind(endpoint) => self.bind(file, endpoint),
            Call::Listen { backlog } => self.listen(file, backlog),
            Call::Accept => self.accept(file),
            Call::Connect(endpoint) => self.connect(file, endpoint),
            Call::Shutdown { how } => self.shutdown(file, how as u8),
            Call::GetSockName => self.endpoint_response(file, false),
            Call::GetPeerName => self.endpoint_response(file, true),
            Call::SetSockOpt { opt, value } => self.set_option(file, opt, value),
            Call::GetSockOpt { opt } => self.get_option(file, opt),
            Call::Poll => self.readiness(file),
            // The target glue creates the S26 event handle and attaches it; the pure core has no
            // kernel handle table.
            Call::Event => Err(Errno::EOPNOTSUPP),
        };
        match result {
            Ok(response_value) => self.write_response(response, &response_value),
            Err(error) => self.write_socket_error(response, error),
        }
    }

    fn listener_port(&self, port: u16) -> Result<u16, Errno> {
        if port != 0 {
            return Ok(port);
        }
        // Bare opens need a port at bind time. Include bindings which have
        // not reached listen yet and therefore are absent from core tables.
        (49152..=u16::MAX).find(|candidate| !self.files.values().any(|entry| {
            matches!(entry, File::Socket(s) if s.transport==Transport::Tcp && s.bound && s.local.port==*candidate)
        })).ok_or(Errno::EADDRINUSE)
    }

    fn bind(&mut self, file: u64, mut endpoint: Endpoint) -> Result<Response, Errno> {
        let (interface, transport, has_socket) = match self.files.get(&file).ok_or(Errno::EBADF)? {
            File::Control => return Err(Errno::EINVAL),
            File::Socket(socket) => (socket.interface, socket.transport, socket.socket.is_some()),
        };
        if has_socket {
            return Err(Errno::EINVAL);
        }
        let interface = if endpoint.ip == [0; 4] {
            interface
        } else {
            self.local_interface(endpoint.ip)?
        };
        match transport {
            Transport::Tcp => {
                endpoint.port = self.listener_port(endpoint.port)?;
                let socket = match self.files.get_mut(&file).ok_or(Errno::EBADF)? {
                    File::Socket(socket) => socket,
                    File::Control => return Err(Errno::EINVAL),
                };
                socket.interface = interface;
                socket.local = endpoint;
                socket.bound = true;
                Ok(Response::Ok)
            }
            Transport::Udp => {
                let id = self.core_mut(interface).udp_bind(endpoint.port)?;
                let socket = match self.files.get_mut(&file).ok_or(Errno::EBADF)? {
                    File::Socket(socket) => socket,
                    File::Control => return Err(Errno::EINVAL),
                };
                socket.socket = Some(id);
                socket.interface = interface;
                socket.local = endpoint;
                socket.bound = true;
                self.apply_options(file);
                Ok(Response::Ok)
            }
            Transport::Icmp | Transport::Control => Err(Errno::EINVAL),
        }
    }

    fn listen_on(
        &mut self,
        interface: Interface,
        port: u16,
        backlog: u16,
        reuse_addr: bool,
        multipath: bool,
    ) -> Result<SocketId, Errno> {
        let id =
            self.core_mut(interface)
                .tcp_listen_reuse(port, usize::from(backlog), reuse_addr)?;
        if multipath
            && interface != Interface::Loopback
            && let Err(error) = self
                .physical(interface)?
                .backend()
                .listen_multipath(id, || crate::multipath::random().map(u64::from_ne_bytes))
        {
            let _ = self.core_mut(interface).close(id);
            return Err(error);
        }
        Ok(id)
    }

    fn listen(&mut self, file: u64, backlog: u16) -> Result<Response, Errno> {
        let (interface, transport, port, has_socket, wildcard, reuse_addr, multipath) =
            match self.files.get(&file).ok_or(Errno::EBADF)? {
                File::Control => return Err(Errno::EINVAL),
                File::Socket(socket) => (
                    socket.interface,
                    socket.transport,
                    socket.port_for_listen(),
                    socket.socket.is_some(),
                    socket.local.ip == [0, 0, 0, 0],
                    socket.reuse_addr,
                    socket.paths.is_some(),
                ),
            };
        if has_socket {
            return Err(Errno::EINVAL);
        }
        if transport != Transport::Tcp {
            return Err(Errno::EOPNOTSUPP);
        }
        // A wildcard bind is one POSIX socket visible on every interface. Raven keeps one
        // `Stack` per interface, so register the same port on every available core and aggregate
        // accept/readiness over them. This is the per-interface divergence recorded in the
        // report: NetBSD `solisten`/`soreceive` demultiplex one socket by local port.
        let interfaces = if wildcard {
            self.interfaces()
        } else {
            vec![interface]
        };
        let port = self.listener_port(port)?;
        let mut created: Vec<(Interface, SocketId)> = Vec::with_capacity(interfaces.len());
        for core_interface in interfaces {
            match self.listen_on(core_interface, port, backlog, reuse_addr, multipath) {
                Ok(id) => created.push((core_interface, id)),
                Err(error) => {
                    for (created_interface, id) in created {
                        let _ = self.core_mut(created_interface).close(id);
                    }
                    return Err(error);
                }
            }
        }
        // Keep the file's original interface as the primary so per-file callers (doorbell
        // identity and the getsockname fallback) stay stable.
        let primary = created
            .iter()
            .position(|(core_interface, _)| *core_interface == interface)
            .unwrap_or(0);
        let (primary_interface, primary_id) = created[primary];
        let socket = match self.files.get_mut(&file).ok_or(Errno::EBADF)? {
            File::Socket(socket) => socket,
            File::Control => return Err(Errno::EINVAL),
        };
        socket.socket = Some(primary_id);
        socket.interface = primary_interface;
        socket.listeners = created;
        socket.listener = true;
        socket.listen_backlog = backlog;
        socket.local.port = port;
        socket.bound = true;
        self.apply_options(file);
        Ok(Response::Ok)
    }

    fn accept(&mut self, file: u64) -> Result<Response, Errno> {
        let (listeners, local, ip_tos, keepalive, multipath) =
            match self.files.get(&file).ok_or(Errno::EBADF)? {
                File::Control => return Err(Errno::EINVAL),
                File::Socket(socket) => {
                    if !socket.listener {
                        return Err(Errno::EINVAL);
                    }
                    (
                        socket.listener_entries(),
                        socket.local,
                        socket.ip_tos,
                        socket.keepalive,
                        socket.paths.is_some(),
                    )
                }
            };
        if listeners.is_empty() {
            return Err(Errno::EBADF);
        }
        let mut accepted = None;
        for &(interface, listener) in &listeners {
            if let Some(socket) = self.core_mut(interface).tcp_accept(listener)? {
                accepted = Some((interface, socket));
                break;
            }
        }
        let Some((interface, socket)) = accepted else {
            return Err(Errno::EAGAIN);
        };
        if ip_tos != 0
            && let Err(error) = self.core_mut(interface).set_socket_option(
                socket,
                u32::from(SockOpt::IpTos.code()),
                i32::from(ip_tos),
            )
        {
            let _ = self.core_mut(interface).close(socket);
            return Err(error);
        }
        if keepalive
            && let Err(error) = self.core_mut(interface).set_socket_option(
                socket,
                u32::from(SockOpt::KeepAlive.code()),
                1,
            )
        {
            let _ = self.core_mut(interface).close(socket);
            return Err(error);
        }
        if self.accepted.len() >= MAX_PENDING_ACCEPTS {
            let _ = self.core_mut(interface).close(socket);
            return Err(Errno::ENFILE);
        }
        let accepted_local = self
            .core_ref(interface)
            .local_endpoint(socket)
            .map(|(ip, port)| Endpoint {
                ip: ip.octets(),
                port,
            })
            .unwrap_or(local);
        let remote = self
            .core_ref(interface)
            .peer_endpoint(socket)
            .map(|(ip, port)| Endpoint {
                ip: ip.octets(),
                port,
            });
        let accept_id = self.next_accept;
        self.next_accept = self.next_accept.checked_add(1).ok_or(Errno::ENFILE)?;
        self.accepted.insert(
            accept_id,
            Accepted {
                multipath,
                listener_file: file,
                socket,
                local: accepted_local,
                remote,
                transport: Transport::Tcp,
                interface,
                ip_tos,
                keepalive,
            },
        );
        Ok(Response::Socket { id: accept_id })
    }

    fn physical(&mut self, interface: Interface) -> Result<&mut Physical, Errno> {
        match interface {
            Interface::Nic => self.nic.as_deref_mut(),
            Interface::Wlan => self.wlan.as_mut().map(|w| w.core.as_mut()),
            Interface::Loopback => None,
        }
        .ok_or(Errno::ENETDOWN)
    }

    fn connect(&mut self, file: u64, endpoint: Endpoint) -> Result<Response, Errno> {
        let (interface, transport, local, bound, has_socket, ip_tos) =
            match self.files.get(&file).ok_or(Errno::EBADF)? {
                File::Control => return Err(Errno::EINVAL),
                File::Socket(socket) => (
                    socket.interface,
                    socket.transport,
                    socket.local,
                    socket.bound,
                    socket.socket.is_some(),
                    socket.ip_tos,
                ),
            };
        if has_socket {
            return Err(Errno::EISCONN);
        }
        let interface = if bound && local.ip != [0; 4] {
            if self.local_interface(local.ip)? != interface {
                return Err(Errno::EADDRNOTAVAIL);
            }
            let available = match interface {
                Interface::Loopback => self.control.up,
                Interface::Nic => {
                    self.wired_carrier && self.nic_control.as_ref().is_some_and(|c| c.up)
                }
                Interface::Wlan => self
                    .wlan
                    .as_ref()
                    .is_some_and(|w| w.carrier && w.control.as_ref().is_some_and(|c| c.up)),
            };
            if !available {
                return Err(Errno::ENETDOWN);
            }
            interface
        } else {
            self.route_interface(endpoint.ip)
        };
        match transport {
            Transport::Tcp => {
                let local_port = bound.then_some(local.port);
                let multipath = interface != Interface::Loopback
                    && matches!(self.files.get(&file),Some(File::Socket(s)) if s.paths.is_some());
                let (id, session) = if multipath {
                    let key = u64::from_ne_bytes(crate::multipath::random()?);
                    let (id, stream) = self.physical(interface)?.backend().connect_multipath(
                        (endpoint.ip, endpoint.port),
                        local_port,
                        ip_tos,
                        key,
                    )?;
                    (
                        id,
                        Some(Box::new(Session::new(
                            stream,
                            interface,
                            None,
                            bound && local.ip != [0; 4],
                        ))),
                    )
                } else {
                    (
                        self.core_mut(interface).tcp_connect_with_tos(
                            (Ipv4Addr::from_octets(endpoint.ip), endpoint.port),
                            local_port,
                            ip_tos,
                        )?,
                        None,
                    )
                };
                // A loopback destination is delivered inside the stack before the call returns
                // (FreeBSD `if_loop`/`ip_input` run in the sender's context). A SYN to a port with
                // no listener therefore completes as a refusal here, not on a later poll; report
                // it from connect instead of handing the caller a socket that only fails on the
                // next read.
                if interface == Interface::Loopback {
                    let state = self
                        .core_ref(interface)
                        .socket_table()
                        .into_iter()
                        .find(|socket| socket.id == id)
                        .map(|socket| socket.state);
                    if state.is_none_or(|state| state == SocketState::Closed) {
                        let _ = self.core_mut(interface).close(id);
                        return Err(Errno::ECONNREFUSED);
                    }
                }
                let socket = match self.files.get_mut(&file).ok_or(Errno::EBADF)? {
                    File::Socket(socket) => socket,
                    File::Control => return Err(Errno::EINVAL),
                };
                socket.socket = Some(id);
                socket.interface = interface;
                socket.remote = Some(endpoint);
                socket.session = session;
                self.apply_options(file);
                Ok(Response::Ok)
            }
            Transport::Udp => {
                let socket = match self.files.get_mut(&file).ok_or(Errno::EBADF)? {
                    File::Socket(socket) => socket,
                    File::Control => return Err(Errno::EINVAL),
                };
                socket.peer = Some(endpoint);
                Ok(Response::Ok)
            }
            Transport::Icmp | Transport::Control => Err(Errno::EINVAL),
        }
    }

    fn shutdown(&mut self, file: u64, how: u8) -> Result<Response, Errno> {
        let (interface, transport, socket) = match self.files.get(&file).ok_or(Errno::EBADF)? {
            File::Control => return Err(Errno::EINVAL),
            File::Socket(socket) => (socket.interface, socket.transport, socket.socket),
        };
        if how > 2 || transport == Transport::Icmp {
            return Err(Errno::EINVAL);
        }
        let write = matches!(how, 1 | 2);
        let read = matches!(how, 0 | 2);
        if write
            && let Some(id) = socket
            && transport == Transport::Tcp
        {
            if let Some(File::Socket(socket)) = self.files.get_mut(&file)
                && let Some(session) = &mut socket.session
            {
                session.stream.shutdown_write()?;
            } else {
                self.core_mut(interface).shutdown_write(id)?;
            }
        }
        let socket = match self.files.get_mut(&file).ok_or(Errno::EBADF)? {
            File::Socket(socket) => socket,
            File::Control => return Err(Errno::EINVAL),
        };
        socket.read_shutdown |= read;
        socket.write_shutdown |= write;
        Ok(Response::Ok)
    }

    fn endpoint_response(&mut self, file: u64, peer: bool) -> Result<Response, Errno> {
        let (interface, socket_id, local, remote, peer_endpoint) =
            match self.files.get(&file).ok_or(Errno::EBADF)? {
                File::Control => return Err(Errno::EINVAL),
                File::Socket(socket) => (
                    socket.interface,
                    socket.socket,
                    socket.local,
                    socket.remote,
                    socket.peer,
                ),
            };
        if let Some(id) = socket_id {
            let core = self.core_ref(interface);
            let endpoint = if peer {
                core.peer_endpoint(id)
            } else {
                core.local_endpoint(id)
            };
            if let Some((ip, port)) = endpoint {
                return Ok(Response::Endpoint(Endpoint {
                    ip: ip.octets(),
                    port,
                }));
            }
        }
        let endpoint = if peer {
            remote.or(peer_endpoint).ok_or(Errno::ENOTCONN)?
        } else {
            local
        };
        Ok(Response::Endpoint(endpoint))
    }

    fn set_option(&mut self, file: u64, opt: SockOpt, value: i32) -> Result<Response, Errno> {
        let (interface, socket_id) = match self.files.get(&file).ok_or(Errno::EBADF)? {
            File::Control => return Err(Errno::EINVAL),
            File::Socket(socket) => (socket.interface, socket.socket),
        };
        if !opt.is_writable() || value < 0 || (opt == SockOpt::IpTos && value > 255) {
            return Err(Errno::EINVAL);
        }
        if opt == SockOpt::TcpNoMptcp && (socket_id.is_some() || value > 1) {
            return Err(Errno::EINVAL);
        }
        if let Some(id) = socket_id {
            self.core_mut(interface)
                .set_socket_option(id, u32::from(opt.code()), value)?;
        }
        let socket = match self.files.get_mut(&file).ok_or(Errno::EBADF)? {
            File::Socket(socket) => socket,
            File::Control => return Err(Errno::EINVAL),
        };
        match opt {
            SockOpt::ReuseAddr => socket.reuse_addr = value != 0,
            SockOpt::RcvBuf => socket.rcvbuf = value,
            SockOpt::SndBuf => socket.sndbuf = value,
            SockOpt::TcpNoDelay => socket.nodelay = value != 0,
            SockOpt::TcpNoMptcp => {
                if socket.transport != Transport::Tcp {
                    return Err(Errno::ENOPROTOOPT);
                }
                if value == 1 {
                    socket.paths = None;
                } else if self.mptcp_default {
                    socket
                        .paths
                        .get_or_insert_with(raven_mptcp::PathManager::new);
                }
            }
            SockOpt::IpTos => {
                socket.ip_tos = u8::try_from(value).map_err(|_| Errno::EINVAL)?;
            }
            SockOpt::KeepAlive => socket.keepalive = value != 0,
            SockOpt::Error => return Err(Errno::EINVAL),
        }
        Ok(Response::Ok)
    }

    /// Live readiness of the socket behind an open file.
    ///
    /// A wildcard listener aggregates the level of every core listener; every other file runs the
    /// core predicate on its one interface and socket id. A control file and a file without a
    /// socket have a defined error instead of a made-up "ready" bit.
    pub fn socket_readiness(&self, file: u64) -> Result<Readiness, Errno> {
        if let Some(File::Socket(socket)) = self.files.get(&file)
            && let Some(session) = &socket.session
        {
            return Ok(session.stream.readiness());
        }
        let (interface, socket, listeners) = match self.files.get(&file).ok_or(Errno::EBADF)? {
            File::Control => return Err(Errno::EINVAL),
            File::Socket(socket) => (socket.interface, socket.socket, socket.listeners.clone()),
        };
        if listeners.is_empty() {
            let id = socket.ok_or(Errno::ENOTCONN)?;
            return self.core_ref(interface).readiness(id);
        }
        // A wildcard listener is one POSIX socket over several cores: the level is the OR of
        // every core's listener (pending connections on any interface). The core predicate is the
        // sole level source for every socket: FreeBSD `SBS_CANTSENDMORE` keeps POLLOUT after
        // SHUT_WR (K279).
        let mut ready = Readiness::NONE;
        for (core_interface, id) in listeners {
            let level = self.core_ref(core_interface).readiness(id)?;
            ready.readable |= level.readable;
            ready.writable |= level.writable;
            ready.hup |= level.hup;
            ready.error |= level.error;
        }
        Ok(ready)
    }

    /// Answer the live readiness query for an open socket file.
    fn readiness(&self, file: u64) -> Result<Response, Errno> {
        let ready = self.socket_readiness(file)?;
        let mut bits = 0i32;
        if ready.readable {
            bits |= READY_READABLE;
        }
        if ready.writable {
            bits |= READY_WRITABLE;
        }
        if ready.hup {
            bits |= READY_HUP;
        }
        if ready.error {
            bits |= READY_ERROR;
        }
        Ok(Response::Value(bits))
    }

    fn get_option(&mut self, file: u64, opt: SockOpt) -> Result<Response, Errno> {
        let (interface, id) = match self.files.get(&file).ok_or(Errno::EBADF)? {
            File::Control => return Err(Errno::EINVAL),
            File::Socket(socket) => (socket.interface, socket.socket),
        };
        // `SO_ERROR` is read-once and cleared (FreeBSD `sogetopt`). The core owns the pending
        // error; netd must not answer from a zero default.
        if opt == SockOpt::Error {
            return match id {
                Some(id) => self
                    .core_mut(interface)
                    .take_socket_error(id)
                    .map(Response::Value),
                None => Ok(Response::Value(0)),
            };
        }
        if let Some(id) = id
            && opt != SockOpt::TcpNoMptcp
        {
            return self
                .core_ref(interface)
                .get_socket_option(id, u32::from(opt.code()))
                .map(Response::Value);
        }
        let socket = match self.files.get(&file).ok_or(Errno::EBADF)? {
            File::Control => return Err(Errno::EINVAL),
            File::Socket(socket) => socket,
        };
        let value = match opt {
            SockOpt::ReuseAddr => i32::from(socket.reuse_addr),
            SockOpt::RcvBuf => socket.rcvbuf,
            SockOpt::SndBuf => socket.sndbuf,
            SockOpt::TcpNoDelay => i32::from(socket.nodelay),
            SockOpt::TcpNoMptcp if socket.transport == Transport::Tcp => {
                i32::from(socket.paths.is_none())
            }
            SockOpt::TcpNoMptcp => return Err(Errno::ENOPROTOOPT),
            SockOpt::IpTos => i32::from(socket.ip_tos),
            SockOpt::KeepAlive => i32::from(socket.keepalive),
            SockOpt::Error => 0,
        };
        Ok(Response::Value(value))
    }

    fn apply_options(&mut self, file: u64) {
        let Some(File::Socket(socket)) = self.files.get(&file) else {
            return;
        };
        let values = [
            (SockOpt::ReuseAddr, i32::from(socket.reuse_addr)),
            (SockOpt::RcvBuf, socket.rcvbuf),
            (SockOpt::SndBuf, socket.sndbuf),
            (SockOpt::TcpNoDelay, i32::from(socket.nodelay)),
            (SockOpt::IpTos, i32::from(socket.ip_tos)),
            (SockOpt::KeepAlive, i32::from(socket.keepalive)),
        ];
        let mut targets = socket.listener_entries();
        if targets.is_empty()
            && let Some(id) = socket.socket
        {
            targets.push((socket.interface, id));
        }
        for (interface, id) in targets {
            for &(option, value) in &values {
                let _ =
                    self.core_mut(interface)
                        .set_socket_option(id, u32::from(option.code()), value);
            }
        }
    }

    fn control_call(&mut self, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
        let request = IfaceRequest::decode(request).map_err(|_| Errno::EINVAL)?;
        match request {
            IfaceRequest::List => {
                let nic = self.nic_iface();
                let wlan = self.wlan_iface();
                let count = 1 + u16::from(nic.is_some()) + u16::from(wlan.is_some());
                let mut offset = 0usize;
                append_iface(response, &mut offset, IfaceResponse::Count { count })?;
                append_iface(response, &mut offset, IfaceResponse::Iface(self.iface()))?;
                for nic in [nic, wlan].into_iter().flatten() {
                    append_iface(response, &mut offset, IfaceResponse::Iface(nic))?;
                }
                Ok(offset)
            }
            IfaceRequest::Get { name } => {
                let iface = if name.as_str() == LOOPBACK_NAME {
                    Some(self.iface())
                } else if name.as_str() == NIC_NAME {
                    self.nic_iface()
                } else if name.as_str() == WLAN_NAME {
                    self.wlan_iface()
                } else {
                    None
                };
                match iface {
                    Some(iface) => {
                        let mut offset = 0usize;
                        append_iface(response, &mut offset, IfaceResponse::Iface(iface))?;
                        Ok(offset)
                    }
                    None => {
                        let mut offset = 0usize;
                        append_iface(response, &mut offset, IfaceResponse::Err(Errno::ENODEV))?;
                        Ok(offset)
                    }
                }
            }
            IfaceRequest::SetAddress { name, addr, prefix } => {
                if prefix > 32 {
                    return self.iface_error(response, Errno::EINVAL);
                }
                if name.as_str() == LOOPBACK_NAME {
                    self.control.addr = addr;
                    self.control.prefix = prefix;
                    self.core
                        .set_ipv4(Ipv4Addr::from_octets(addr), prefix, None);
                    self.iface_ok(response)
                } else if let Some(interface) = self.interface_for_name(name.as_str()) {
                    let Some(nic) = self.control_mut(interface) else {
                        return self.iface_error(response, Errno::ENODEV);
                    };
                    nic.addr = addr;
                    nic.prefix = prefix;
                    let gateway = nic.gateway;
                    self.core_mut(interface).set_ipv4(
                        Ipv4Addr::from_octets(addr),
                        prefix,
                        gateway.map(Ipv4Addr::from_octets),
                    );
                    self.iface_ok(response)
                } else {
                    self.iface_error(response, Errno::ENODEV)
                }
            }
            IfaceRequest::SetState { name, up } => {
                if name.as_str() == LOOPBACK_NAME {
                    self.control.up = up;
                    self.iface_ok(response)
                } else if let Some(interface) = self.interface_for_name(name.as_str()) {
                    let Some(nic) = self.control_mut(interface) else {
                        return self.iface_error(response, Errno::ENODEV);
                    };
                    nic.up = up;
                    self.iface_ok(response)
                } else {
                    self.iface_error(response, Errno::ENODEV)
                }
            }
            IfaceRequest::RouteAdd { route } => {
                self.add_route(Interface::Loopback, route)?;
                self.iface_ok(response)
            }
            IfaceRequest::RouteDel { dest, prefix } => {
                self.delete_route(Interface::Loopback, dest, prefix)?;
                self.iface_ok(response)
            }
            IfaceRequest::RouteList => {
                let mut offset = 0usize;
                let mut entries = Vec::new();
                for interface in self.interfaces() {
                    let name = interface_name(interface);
                    for route in self.core_ref(interface).routes() {
                        let mut flags = ROUTE_UP;
                        if route.gateway.is_some() {
                            flags |= ROUTE_GATEWAY;
                        }
                        if route.prefix_len == 32 {
                            flags |= ROUTE_HOST;
                        }
                        entries.push(IfaceResponse::RouteInfo(RouteInfo {
                            dest: route.dest.octets(),
                            prefix: route.prefix_len,
                            flags,
                            iface: IfName::new(name).ok_or(Errno::EINVAL)?,
                            gateway: route.gateway.map(|gateway| gateway.octets()),
                        }));
                    }
                }
                let count = u16::try_from(entries.len()).map_err(|_| Errno::E2BIG)?;
                append_iface(response, &mut offset, IfaceResponse::Count { count })?;
                for entry in entries {
                    append_iface(response, &mut offset, entry)?;
                }
                Ok(offset)
            }
            IfaceRequest::RouteAddOn { name, route } => {
                let Some(interface) = self.interface_for_name(name.as_str()) else {
                    return self.iface_error(response, Errno::ENODEV);
                };
                self.add_route(interface, route)?;
                self.iface_ok(response)
            }
            IfaceRequest::RouteDelOn { name, dest, prefix } => {
                let Some(interface) = self.interface_for_name(name.as_str()) else {
                    return self.iface_error(response, Errno::ENODEV);
                };
                self.delete_route(interface, dest, prefix)?;
                self.iface_ok(response)
            }
            IfaceRequest::DhcpLease { name } => {
                let interface = if name.as_str() == "auto" {
                    // Same default route as new outbound connections. An expired
                    // or unavailable link must not continue supplying its DNS.
                    self.route_interface([0; 4])
                } else if let Some(interface) = self.interface_for_name(name.as_str()) {
                    interface
                } else {
                    return self.iface_error(response, Errno::ENODEV);
                };
                // A lease may be live or the synthetic static lease that carries the configured
                // DNS list to resolvd.
                let Some(lease) = self.lease_for(interface) else {
                    return self.iface_error(response, Errno::ENOENT);
                };
                let mut offset = 0usize;
                append_iface(
                    response,
                    &mut offset,
                    IfaceResponse::DhcpLease(DhcpLeaseInfo {
                        addr: lease.address.octets(),
                        prefix: lease.prefix_len,
                        router: lease.router.map(|router| router.octets()),
                        dns: lease.dns.iter().map(|server| server.octets()).collect(),
                        renew_ms: lease_timer_ms(lease.renew_at_ms, self.now_ms),
                        rebind_ms: lease_timer_ms(lease.rebind_at_ms, self.now_ms),
                        expires_ms: lease_timer_ms(lease.expires_at_ms, self.now_ms),
                    }),
                )?;
                Ok(offset)
            }
            IfaceRequest::SocketList => {
                let mut offset = 0usize;
                let mut entries = Vec::new();
                for interface in self.interfaces() {
                    let name = interface_name(interface);
                    for socket in self.core_ref(interface).socket_table() {
                        entries.push(IfaceResponse::Socket(socket_entry(name, socket)?));
                    }
                }
                let count = u16::try_from(entries.len()).map_err(|_| Errno::E2BIG)?;
                append_iface(response, &mut offset, IfaceResponse::Count { count })?;
                for entry in entries {
                    append_iface(response, &mut offset, entry)?;
                }
                Ok(offset)
            }
            IfaceRequest::Counters { name } => {
                let Some(interface) = self.interface_for_name(name.as_str()) else {
                    return self.iface_error(response, Errno::ENODEV);
                };
                let Some(counters) = self.core_ref(interface).interface_counters() else {
                    return self.iface_error(response, Errno::EOPNOTSUPP);
                };
                let mut offset = 0usize;
                append_iface(
                    response,
                    &mut offset,
                    IfaceResponse::Counters(CounterInfo {
                        rx_packets: counters.rx_packets,
                        tx_packets: counters.tx_packets,
                        rx_bytes: counters.rx_bytes,
                        tx_bytes: counters.tx_bytes,
                        rx_errors: counters.rx_errors,
                        tx_errors: counters.tx_errors,
                        rx_drops: counters.rx_drops,
                        tx_drops: counters.tx_drops,
                    }),
                )?;
                Ok(offset)
            }
            IfaceRequest::ArpList => {
                let mut offset = 0usize;
                append_iface(response, &mut offset, IfaceResponse::Count { count: 0 })?;
                Ok(offset)
            }
            IfaceRequest::Quiesce => {
                let count = u16::try_from(self.quiesce_connections()).unwrap_or(u16::MAX);
                let mut offset = 0usize;
                append_iface(response, &mut offset, IfaceResponse::Count { count })?;
                Ok(offset)
            }
            IfaceRequest::ReloadFirewall => {
                #[cfg(target_os = "none")]
                {
                    self.reload_firewall_with(crate::filter::load(), response)
                }
                #[cfg(not(target_os = "none"))]
                {
                    self.iface_error(response, Errno::EOPNOTSUPP)
                }
            }
        }
    }

    fn interfaces(&self) -> Vec<Interface> {
        let mut interfaces = alloc::vec![Interface::Loopback];
        if self.nic.is_some() {
            interfaces.push(Interface::Nic);
        }
        if self.has_wlan() {
            interfaces.push(Interface::Wlan);
        }
        interfaces
    }

    fn control_mut(&mut self, interface: Interface) -> Option<&mut NicControl> {
        match interface {
            Interface::Loopback => None,
            Interface::Nic => self.nic_control.as_mut(),
            Interface::Wlan => self.wlan.as_mut()?.control.as_mut(),
        }
    }

    fn interface_for_name(&self, name: &str) -> Option<Interface> {
        if name == LOOPBACK_NAME {
            Some(Interface::Loopback)
        } else if name == NIC_NAME && self.nic.is_some() {
            Some(Interface::Nic)
        } else if name == WLAN_NAME && self.has_wlan() {
            Some(Interface::Wlan)
        } else {
            None
        }
    }

    fn interface_mtu(&self, interface: Interface) -> Result<usize, Errno> {
        match interface {
            Interface::Loopback => Ok(usize::from(LOOPBACK_MTU)),
            Interface::Wlan => self
                .wlan
                .as_ref()
                .map(|w| usize::from(w.config.mtu))
                .ok_or(Errno::ENODEV),
            Interface::Nic => self
                .nic_config
                .map(|config| usize::from(config.mtu))
                .ok_or(Errno::ENODEV),
        }
    }

    fn add_route(
        &mut self,
        interface: Interface,
        route: raven_proto_net::Route,
    ) -> Result<(), Errno> {
        if route.prefix > 32 {
            return Err(Errno::EINVAL);
        }
        let mtu = self.interface_mtu(interface)?;
        self.core_mut(interface).add_route(RouteEntry {
            dest: Ipv4Addr::from_octets(route.dest),
            prefix_len: route.prefix,
            gateway: route.gateway.map(Ipv4Addr::from_octets),
            mtu,
        })
    }

    fn delete_route(
        &mut self,
        interface: Interface,
        dest: [u8; 4],
        prefix: u8,
    ) -> Result<(), Errno> {
        if prefix > 32 {
            return Err(Errno::EINVAL);
        }
        self.core_mut(interface)
            .delete_route(Ipv4Addr::from_octets(dest), prefix)
    }

    fn iface(&self) -> IfaceInfo {
        let flags = IF_LINK_UP | IF_LOOPBACK | if self.control.up { IF_UP } else { 0 };
        IfaceInfo {
            name: IfName::new(LOOPBACK_NAME).unwrap_or(IfName::new("lo").expect("constant name")),
            addr: self.control.addr,
            prefix: self.control.prefix,
            flags,
            mtu: LOOPBACK_MTU,
            mac: [0; 6],
        }
    }

    fn wlan_iface(&self) -> Option<IfaceInfo> {
        let wlan = self.wlan.as_ref()?;
        let control = wlan.control.as_ref()?;
        Some(IfaceInfo {
            name: IfName::new(WLAN_NAME)?,
            addr: control.addr,
            prefix: control.prefix,
            flags: if wlan.carrier { IF_LINK_UP } else { 0 } | if control.up { IF_UP } else { 0 },
            mtu: wlan.config.mtu,
            mac: wlan.config.mac,
        })
    }

    fn nic_iface(&self) -> Option<IfaceInfo> {
        let config = self.nic_config?;
        let control = self.nic_control.as_ref()?;
        let lease = self.nic.as_ref().and_then(|nic| nic.dhcp_lease());
        let (addr, prefix) = lease
            .as_ref()
            .map(|lease| (lease.address.octets(), lease.prefix_len))
            .unwrap_or((control.addr, control.prefix));
        let flags =
            if self.wired_carrier { IF_LINK_UP } else { 0 } | if control.up { IF_UP } else { 0 };
        Some(IfaceInfo {
            name: IfName::new(NIC_NAME)?,
            addr,
            prefix,
            flags,
            mtu: config.mtu,
            mac: config.mac,
        })
    }

    #[cfg(any(target_os = "none", test))]
    fn reload_firewall_with(
        &mut self,
        loaded: Result<Option<raven_pf::Ruleset>, crate::filter::LoadError>,
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        match loaded {
            Ok(Some(ruleset)) => {
                self.filter_policy.replace_ruleset(Some(ruleset));
                self.iface_ok(response)
            }
            Ok(None) => self.iface_error(response, Errno::ENOENT),
            Err(crate::filter::LoadError::NotReady) => self.iface_error(response, Errno::EAGAIN),
            Err(crate::filter::LoadError::Invalid(_)) => self.iface_error(response, Errno::EINVAL),
        }
    }

    fn iface_ok(&self, response: &mut [u8]) -> Result<usize, Errno> {
        let mut offset = 0usize;
        append_iface(response, &mut offset, IfaceResponse::Ok)?;
        Ok(offset)
    }

    fn iface_error(&self, response: &mut [u8], error: Errno) -> Result<usize, Errno> {
        let mut offset = 0usize;
        append_iface(response, &mut offset, IfaceResponse::Err(error))?;
        Ok(offset)
    }

    fn write_response(&self, response: &mut [u8], value: &Response) -> Result<usize, Errno> {
        value.encode(response).map_err(|_| Errno::E2BIG)
    }

    fn write_socket_error(&self, response: &mut [u8], error: Errno) -> Result<usize, Errno> {
        self.write_response(response, &Response::Err(error))
    }
}

/// Format the `nic:release` DHCP marker from the live lease.
pub fn release_dhcp_line(lease: &DhcpLease) -> Option<alloc::string::String> {
    let gateway = lease.router?;
    let line = match lease.dns.first() {
        Some(dns) => alloc::format!(
            "dhcp {}/{} {} {}\n",
            lease.address,
            lease.prefix_len,
            gateway,
            dns
        ),
        None => alloc::format!(
            "dhcp {}/{} {} none\n",
            lease.address,
            lease.prefix_len,
            gateway
        ),
    };
    Some(line)
}

/// Format the `nic:release` ping marker from one gateway reply.
#[must_use]
pub fn release_ping_line(ping: ReleasePing) -> alloc::string::String {
    alloc::format!(
        "ping {}.{}.{}.{} tx=1 rx=1 rtt_ms={}\n",
        ping.target[0],
        ping.target[1],
        ping.target[2],
        ping.target[3],
        ping.rtt_ms
    )
}

fn lease_control(lease: &DhcpLease) -> Option<NicControl> {
    let addr = lease.address.octets();
    if !usable_unicast(addr) || lease.prefix_len == 0 || lease.prefix_len > 32 {
        return None;
    }
    let gateway = lease.router.map(|router| router.octets());
    if gateway.is_some_and(|gateway| !usable_unicast(gateway)) {
        return None;
    }
    if lease
        .dns
        .iter()
        .any(|server| !usable_unicast(server.octets()))
    {
        return None;
    }
    Some(NicControl {
        addr,
        prefix: lease.prefix_len,
        gateway,
        up: true,
    })
}

fn usable_unicast(address: [u8; 4]) -> bool {
    let value = u32::from_be_bytes(address);
    value != 0 && value != u32::MAX && address[0] != 127 && (address[0] & 0xf0) != 0xe0
}

fn lease_timer_ms(at: Option<i64>, now_ms: i64) -> u32 {
    let Some(at) = at else {
        return DHCP_TIMER_UNKNOWN;
    };
    let remaining = at.saturating_sub(now_ms).max(0);
    u32::try_from(remaining).unwrap_or(u32::MAX - 1)
}

fn interface_name(interface: Interface) -> &'static str {
    match interface {
        Interface::Loopback => LOOPBACK_NAME,
        Interface::Nic => NIC_NAME,
        Interface::Wlan => WLAN_NAME,
    }
}

fn socket_entry(name: &str, socket: CoreSocket) -> Result<SocketEntry, Errno> {
    let (transport, state) = match (socket.transport, socket.state) {
        (SocketTransport::Tcp, SocketState::Closed) => (SOCKET_TCP, SOCKET_STATE_CLOSED),
        (SocketTransport::Tcp, SocketState::Listen) => (SOCKET_TCP, SOCKET_STATE_LISTEN),
        (SocketTransport::Tcp, SocketState::SynSent) => (SOCKET_TCP, SOCKET_STATE_SYN_SENT),
        (SocketTransport::Tcp, SocketState::SynReceived) => (SOCKET_TCP, SOCKET_STATE_SYN_RECEIVED),
        (SocketTransport::Tcp, SocketState::Established) => (SOCKET_TCP, SOCKET_STATE_ESTABLISHED),
        (SocketTransport::Tcp, SocketState::FinWait1) => (SOCKET_TCP, SOCKET_STATE_FIN_WAIT_1),
        (SocketTransport::Tcp, SocketState::FinWait2) => (SOCKET_TCP, SOCKET_STATE_FIN_WAIT_2),
        (SocketTransport::Tcp, SocketState::CloseWait) => (SOCKET_TCP, SOCKET_STATE_CLOSE_WAIT),
        (SocketTransport::Tcp, SocketState::Closing) => (SOCKET_TCP, SOCKET_STATE_CLOSING),
        (SocketTransport::Tcp, SocketState::LastAck) => (SOCKET_TCP, SOCKET_STATE_LAST_ACK),
        (SocketTransport::Tcp, SocketState::TimeWait) => (SOCKET_TCP, SOCKET_STATE_TIME_WAIT),
        (SocketTransport::Udp, _) => (SOCKET_UDP, SOCKET_STATE_UDP),
        (SocketTransport::Icmp, _) => (SOCKET_ICMP, SOCKET_STATE_ICMP),
        (SocketTransport::Tcp, _) => (SOCKET_TCP, SOCKET_STATE_CLOSED),
    };
    let (local, local_port) = socket.local.unwrap_or((Ipv4Addr::UNSPECIFIED, 0));
    Ok(SocketEntry {
        id: socket.id.0,
        transport,
        state,
        iface: IfName::new(name).ok_or(Errno::EINVAL)?,
        local: local.octets(),
        local_port,
        remote: socket.remote.map(|remote| remote.0.octets()),
        remote_port: socket.remote.map(|remote| remote.1).unwrap_or(0),
        rx_queue: socket.rx_queue,
        tx_queue: socket.tx_queue,
    })
}

fn append_iface(
    response: &mut [u8],
    offset: &mut usize,
    value: IfaceResponse,
) -> Result<(), Errno> {
    let mut record = [0u8; 128];
    let length = value.encode(&mut record).map_err(|_| Errno::E2BIG)?;
    let start = *offset;
    let end = start.checked_add(length).ok_or(Errno::E2BIG)?;
    if end > response.len() {
        return Err(Errno::E2BIG);
    }
    response[start..end].copy_from_slice(record.get(..length).ok_or(Errno::E2BIG)?);
    *offset = end;
    Ok(())
}

#[cfg(test)]
#[path = "netd_ut.rs"]
mod tests;
