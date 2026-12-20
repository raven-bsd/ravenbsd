// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The stack object, poll loop, timers and event transitions.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use core::fmt;

use raven_abi::errno::Errno;
use raven_prng::{Generator, seed_from_entropy};

use crate::device::Device;
use crate::event::{Event, PollResult, SocketId};
use crate::ipv6_stack::{Ipv6Config, Neighbor6Cache, V6Address};
use crate::neighbor::NeighborCache;
use crate::observability::{Counters, Tunables};
use crate::reassembly::Reassembly;
use crate::route::RouteTable;
use crate::socket::{Kind, SocketTable};
use crate::time::{Duration, Instant};

/// Maximum number of armed timers. Exceeding it returns [`Errno::ENOMEM`] rather than allocating
/// without bound.
pub const MAX_TIMERS: usize = 256;

/// Maximum frames copied out of the device in one poll.
const MAX_RX_BATCH: usize = 256;

/// An IPv4 address at the stack boundary.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Ipv4Addr([u8; 4]);

impl Ipv4Addr {
    /// The unspecified address `0.0.0.0`.
    pub const UNSPECIFIED: Self = Self([0; 4]);

    /// Construct an address from its four octets.
    #[must_use]
    pub const fn new(octets: [u8; 4]) -> Self {
        Self(octets)
    }

    /// Return the four octets in wire order.
    #[must_use]
    pub const fn octets(self) -> [u8; 4] {
        self.0
    }

    /// Whether this is the unspecified address.
    #[must_use]
    pub const fn is_unspecified(self) -> bool {
        matches!(self.0, [0, 0, 0, 0])
    }

    /// Whether this is the limited broadcast address.
    #[must_use]
    pub const fn is_broadcast(self) -> bool {
        matches!(self.0, [0xff, 0xff, 0xff, 0xff])
    }

    /// Whether this is an IPv4 multicast address.
    #[must_use]
    pub const fn is_multicast(self) -> bool {
        self.0[0] & 0xf0 == 0xe0
    }
}

impl From<[u8; 4]> for Ipv4Addr {
    fn from(octets: [u8; 4]) -> Self {
        Self(octets)
    }
}

impl fmt::Debug for Ipv4Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for Ipv4Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d] = self.0;
        write!(f, "{a}.{b}.{c}.{d}")
    }
}

/// IPv4 configuration set by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv4Config {
    /// Interface address.
    pub addr: Ipv4Addr,
    /// Prefix length, 0..=32.
    pub prefix_len: u8,
    /// Optional default gateway.
    pub gateway: Option<Ipv4Addr>,
}

/// The stack's resource limits and identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StackConfig {
    /// Hardware address used for Ethernet framing, if the stack has one.
    pub hardware_addr: Option<[u8; 6]>,
    /// Maximum number of simultaneous sockets, including listeners.
    pub max_sockets: usize,
    /// Receive buffer cap per socket, in bytes.
    pub rx_queue_bytes: usize,
    /// Transmit buffer cap per socket, in bytes.
    pub tx_queue_bytes: usize,
    /// Global cap for reassembly buffers, in bytes.
    pub reassembly_bytes: usize,
    /// Maximum neighbour-cache entries.
    pub neighbor_cache_entries: usize,
    /// Outbound ICMP error token-bucket refill rate, packets per second.
    pub icmp_error_rate_pps: u32,
    /// Outbound ICMP error token-bucket burst size.
    pub icmp_error_burst: u32,
    /// Initial retransmission timeout before any RTT sample.
    pub rto_initial_ms: u64,
    /// Minimum retransmission timeout.
    pub rto_min_ms: u64,
    /// Maximum retransmission timeout.
    pub rto_max_ms: u64,
    /// Retransmissions before a connection gives up.
    pub rto_max_retransmits: u8,
    /// RTO clock granularity in milliseconds.
    pub clock_granularity_ms: u64,
    /// Minimum MSS we accept from a peer.
    pub mss_floor: u16,
    /// Maximum MSS we announce.
    pub mss_ceiling: u16,
    /// Offer window scaling.
    pub window_scaling: bool,
    /// Offer timestamps and enable PAWS.
    pub timestamps: bool,
}

impl Default for StackConfig {
    /// Modest host defaults: 64 sockets, 64 KiB per socket direction, 256 KiB of reassembly
    /// memory and 64 neighbour entries. They are small enough for a server and large enough for
    /// the conformance tests; every value is caller-overridable.
    fn default() -> Self {
        Self {
            hardware_addr: None,
            max_sockets: 64,
            rx_queue_bytes: 64 * 1024,
            tx_queue_bytes: 64 * 1024,
            reassembly_bytes: 256 * 1024,
            neighbor_cache_entries: 64,
            icmp_error_rate_pps: 10,
            icmp_error_burst: 10,
            rto_initial_ms: 1000,
            rto_min_ms: 200,
            rto_max_ms: 60_000,
            rto_max_retransmits: 6,
            clock_granularity_ms: 1,
            mss_floor: 536,
            mss_ceiling: 1460,
            window_scaling: true,
            timestamps: true,
        }
    }
}

/// A timer identifier, unique for the lifetime of the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimerId(pub u64);

pub(crate) struct Timer {
    pub(crate) id: TimerId,
    pub(crate) deadline: Instant,
}

/// A standalone TCP/IP stack over one [`Device`].
pub struct Stack<D: Device> {
    pub(crate) device: D,
    pub(crate) config: StackConfig,
    pub(crate) sockets: SocketTable,
    pub(crate) events: VecDeque<Event>,
    pub(crate) timers: Vec<Timer>,
    pub(crate) next_timer_id: u64,
    pub(crate) expired: Vec<TimerId>,
    pub(crate) drops: usize,
    pub(crate) now: Instant,
    #[allow(dead_code)]
    pub(crate) rng: Generator,
    pub(crate) ipv4: Option<Ipv4Config>,
    pub(crate) routes: RouteTable,
    pub(crate) neighbors: NeighborCache,
    pub(crate) reassembly: Reassembly,
    pub(crate) pmtu4: BTreeMap<Ipv4Addr, (u32, Instant)>,
    pub(crate) next_ip_id: u16,
    pub(crate) pending_tx_frames: usize,
    pub(crate) ip_errors: Vec<(Ipv4Addr, Errno)>,
    pub(crate) arp_requests: usize,
    pub(crate) next_ephemeral: u16,
    /// The DHCPv4 client, while one is running.
    pub(crate) dhcp: Option<crate::dhcp::Dhcp>,
    pub(crate) dhcp_retry: crate::dhcp::RetryConfig,
    /// Reused receive staging: frames of one poll batch are copied here, not into fresh vectors.
    pub(crate) rx_arena: Vec<u8>,
    pub(crate) rx_spans: Vec<(usize, usize)>,
    /// Live randomised ephemeral-port allocator (C17).
    pub(crate) ports: crate::table::PortAllocator,
    /// Live TIME-WAIT membership and recycling (C17).
    pub(crate) timewait: crate::table::TimeWaitTable<crate::table::TimeWaitSlot>,
    /// FreeBSD-aligned SYN cache for embryonic connections (K276).
    pub(crate) syncache: crate::syncache::Syncache,
    /// FreeBSD-aligned ISN and timestamp-offset state (K278).
    pub(crate) isn: crate::isn::IsnState,
    pub(crate) option_override: Option<Vec<u8>>,
    #[allow(dead_code)] // Used when the tcp-md5 feature is enabled.
    pub(crate) md5_keys: BTreeMap<u16, Vec<u8>>,
    #[allow(dead_code)] // Used when the tcp-ao feature is enabled.
    pub(crate) ao_keys: BTreeMap<u16, Vec<crate::signature::AoKey>>,
    #[allow(dead_code)] // Read by the signature test hook.
    pub(crate) signature_failures: usize,
    pub(crate) icmp_tokens: u32,
    pub(crate) icmp_last_refill: Instant,
    pub(crate) icmp_errors_sent: usize,
    pub(crate) icmp_redirects: usize,
    pub(crate) ipv6: Ipv6Config,
    pub(crate) ipv6_states: BTreeMap<crate::ipv6_stack::Ipv6Addr, V6Address>,
    pub(crate) ipv6_dad: Vec<(crate::ipv6_stack::Ipv6Addr, Instant)>,
    pub(crate) ipv6_neighbors: Neighbor6Cache,
    pub(crate) ipv6_gateway: Option<crate::ipv6_stack::Ipv6Addr>,
    pub(crate) slaac_enabled: bool,
    pub(crate) v4_mapped_enabled: bool,
    pub(crate) pmtu6: BTreeMap<crate::ipv6_stack::Ipv6Addr, usize>,
    pub(crate) dad_conflicts: usize,
    pub(crate) nd_bad_hop_limit: usize,
    pub(crate) nd_fragments: usize,
    pub(crate) icmpv6_errors_sent: usize,
    pub(crate) router_solicitations: usize,
    #[cfg(any(test, feature = "testutil"))]
    pub(crate) delivered: Vec<(u8, Vec<u8>)>,
    #[cfg(any(test, feature = "testutil"))]
    pub(crate) tcp_debug: Vec<(u16, u16, u8, u32, u32)>,
    pub(crate) tcp_data_delivered: usize,
    pub(crate) counters: Counters,
    pub(crate) cookie_secret: u64,
    pub(crate) tunables: Tunables,
    pub(crate) challenge_global_tokens: u32,
    pub(crate) challenge_global_last: Instant,
    #[allow(dead_code)] // Read by the testutil urgent-segment hook.
    pub(crate) tcp_urgent_seen: usize,
    #[allow(dead_code)] // Read by the testutil SYN,ACK count hook.
    pub(crate) tcp_synacks: usize,
    #[cfg(any(test, feature = "testutil"))]
    pub(crate) trace: Vec<Vec<u8>>,
    #[cfg(any(test, feature = "testutil"))]
    pub(crate) trace_enabled: bool,
}

impl<D: Device> Stack<D> {
    /// Create a stack over `device`.
    ///
    /// `seed` is the only entropy source; the same seed, inputs and `now` sequence reproduce the
    /// same bytes and event trace. `now` is the initial monotonic time.
    #[must_use]
    pub fn new(device: D, config: StackConfig, seed: u64, now: Instant) -> Self {
        let mut rng = Generator::from_seed(&seed_from_entropy(seed, 0));
        let mut ephemeral_seed = [0u8; 2];
        rng.fill(&mut ephemeral_seed);
        let mut isn_secret = [0u8; crate::isn::ISN_SECRET_LENGTH];
        rng.fill(&mut isn_secret);
        let mut ts_secret = [0u8; crate::isn::ISN_SECRET_LENGTH];
        rng.fill(&mut ts_secret);
        let next_ephemeral = 49_152u16.saturating_add(u16::from_le_bytes(ephemeral_seed) % 16_384);
        let cookie_seed = seed_from_entropy(seed, 0xc0_0c);
        let mut secret_bytes = [0u8; 8];
        secret_bytes.copy_from_slice(&cookie_seed[..8]);
        let cookie_secret = u64::from_le_bytes(secret_bytes);
        let tunables = Tunables {
            rto_initial: config.rto_initial_ms,
            rto_min: config.rto_min_ms,
            rto_max: config.rto_max_ms,
            rto_max_retries: u64::from(config.rto_max_retransmits),
            mss_floor: u64::from(config.mss_floor),
            mss_ceiling: u64::from(config.mss_ceiling),
            window_scale_enable: u64::from(config.window_scaling),
            timestamps_enable: u64::from(config.timestamps),
            send_buffer_default: config.tx_queue_bytes as u64,
            recv_buffer_default: config.rx_queue_bytes as u64,
            ..Tunables::default()
        };
        Self {
            device,
            config,
            sockets: SocketTable::new(
                config.max_sockets,
                cookie_secret,
                usize::try_from(tunables.hash_chain_max).unwrap_or(8),
            ),
            events: VecDeque::new(),
            timers: Vec::new(),
            next_timer_id: 1,
            expired: Vec::new(),
            drops: 0,
            now,
            rng,
            ipv4: None,
            routes: RouteTable::new(32),
            neighbors: NeighborCache::new(config.neighbor_cache_entries),
            reassembly: Reassembly::new(
                config.reassembly_bytes,
                crate::ipv4_stack::REASSEMBLY_TIMEOUT_MS,
            ),
            pmtu4: BTreeMap::new(),
            next_ip_id: 1,
            pending_tx_frames: 0,
            ip_errors: Vec::new(),
            arp_requests: 0,
            next_ephemeral,
            dhcp: None,
            dhcp_retry: crate::dhcp::RetryConfig::default(),
            rx_arena: Vec::new(),
            rx_spans: Vec::new(),
            ports: crate::table::PortAllocator::new(
                u16::try_from(tunables.port_range_first).unwrap_or(32_768),
                u16::try_from(tunables.port_range_last).unwrap_or(60_999),
                cookie_secret ^ 0x706f_7274,
            ),
            timewait: crate::table::TimeWaitTable::new(
                usize::try_from(tunables.timewait_max).unwrap_or(65_536),
            ),
            syncache: crate::syncache::Syncache::new(crate::syncache::SyncacheConfig::default()),
            isn: crate::isn::IsnState::new(1_000, isn_secret, ts_secret),
            option_override: None,
            md5_keys: BTreeMap::new(),
            ao_keys: BTreeMap::new(),
            signature_failures: 0,
            icmp_tokens: config.icmp_error_burst,
            icmp_last_refill: now,
            icmp_errors_sent: 0,
            icmp_redirects: 0,
            ipv6: Ipv6Config::default(),
            ipv6_states: BTreeMap::new(),
            ipv6_dad: Vec::new(),
            ipv6_neighbors: Neighbor6Cache::new(config.neighbor_cache_entries),
            ipv6_gateway: None,
            slaac_enabled: false,
            v4_mapped_enabled: false,
            pmtu6: BTreeMap::new(),
            dad_conflicts: 0,
            nd_bad_hop_limit: 0,
            nd_fragments: 0,
            icmpv6_errors_sent: 0,
            router_solicitations: 0,
            #[cfg(any(test, feature = "testutil"))]
            delivered: Vec::new(),
            #[cfg(any(test, feature = "testutil"))]
            tcp_debug: Vec::new(),
            tcp_data_delivered: 0,
            counters: Counters::default(),
            cookie_secret,
            tunables,
            challenge_global_tokens: 1000,
            challenge_global_last: now,
            tcp_urgent_seen: 0,
            tcp_synacks: 0,
            #[cfg(any(test, feature = "testutil"))]
            trace: Vec::new(),
            #[cfg(any(test, feature = "testutil"))]
            trace_enabled: false,
        }
    }

    /// The configuration this stack was created with.
    #[must_use]
    pub const fn config(&self) -> &StackConfig {
        &self.config
    }

    /// The device capabilities.
    #[must_use]
    pub fn capabilities(&self) -> crate::DeviceCaps {
        self.device.capabilities()
    }

    /// Whether all frames handed to the device have been consumed by the link.
    pub fn tx_idle(&mut self) -> bool {
        self.device.tx_idle()
    }

    /// Drain the device, run timers and refresh readiness transitions.
    ///
    /// The protocol pipeline is empty in this skeleton: received frames are counted and dropped.
    pub fn poll(&mut self, now: Instant) -> PollResult {
        self.poll_inner(now, false)
    }

    /// Poll for a caller that discards events for released handles. Free TCP
    /// records once both the application and the protocol have finished with
    /// them. Plain `poll` keeps the final state available for inspection.
    pub fn poll_and_reap(&mut self, now: Instant) -> PollResult {
        self.poll_inner(now, true)
    }

    fn poll_inner(&mut self, now: Instant, reap: bool) -> PollResult {
        self.now = now;
        let mut result = PollResult::default();

        let mut index = 0;
        while index < self.timers.len() {
            if self.timers[index].deadline <= now {
                let timer = self.timers.remove(index);
                let lateness = now.saturating_since(timer.deadline).as_millis();
                if lateness > 1 {
                    self.counters.timer_early = self.counters.timer_early.wrapping_add(1);
                }
                if lateness > self.tunables.timer_late_threshold {
                    self.counters.timer_missed = self.counters.timer_missed.wrapping_add(1);
                }
                self.expired.push(timer.id);
            } else {
                index += 1;
            }
        }

        #[cfg(any(test, feature = "testutil"))]
        let trace_enabled = self.trace_enabled;
        let device = &mut self.device;
        #[cfg(any(test, feature = "testutil"))]
        let trace = &mut self.trace;
        let mut arena = core::mem::take(&mut self.rx_arena);
        let mut spans = core::mem::take(&mut self.rx_spans);
        arena.clear();
        spans.clear();
        let mut overflow = 0usize;
        loop {
            let mut count = 0usize;
            let received = device.receive(now, &mut |_frame| {
                count += 1;
                #[cfg(any(test, feature = "testutil"))]
                if trace_enabled {
                    trace.push(_frame.to_vec());
                }
                if spans.len() < MAX_RX_BATCH {
                    spans.push((arena.len(), _frame.len()));
                    arena.extend_from_slice(_frame);
                } else {
                    overflow = overflow.saturating_add(1);
                }
            });
            result.rx_frames = result.rx_frames.saturating_add(count);
            if !received || count == 0 {
                break;
            }
        }
        self.drops = self.drops.saturating_add(overflow);
        for &(start, length) in &spans {
            self.handle_frame(&arena[start..start + length], now);
        }
        self.rx_arena = arena;
        self.rx_spans = spans;
        self.retry_tcp_sends();
        self.dhcp_step(now);
        self.process_ip_timers(now);
        self.observe_hash_chains();

        self.refresh_events(reap);
        result.tx_frames = self.pending_tx_frames;
        self.pending_tx_frames = 0;
        result.dropped = self.drops;
        self.drops = 0;
        result
    }

    /// Return how long the caller may sleep before the next [`Self::poll`], or `None` when no
    /// timer is armed.
    #[must_use]
    pub fn next_poll_delay(&mut self, now: Instant) -> Option<Duration> {
        let mut earliest: Option<Instant> = None;
        for timer in &self.timers {
            earliest = Some(match earliest {
                Some(deadline) if deadline <= timer.deadline => deadline,
                _ => timer.deadline,
            });
        }
        if let Some(dhcp_deadline) = self.dhcp_deadline() {
            earliest = Some(match earliest {
                Some(current) if current <= dhcp_deadline => current,
                _ => dhcp_deadline,
            });
        }
        if let Some(tcp_deadline) = self.next_tcp_deadline() {
            earliest = Some(match earliest {
                Some(current) if current <= tcp_deadline => current,
                _ => tcp_deadline,
            });
        }
        let deadline = earliest?;
        if deadline <= now {
            Some(Duration::ZERO)
        } else {
            Some(deadline.saturating_since(now))
        }
    }

    /// Arm a timer. A deadline at or before `now` fires on the next poll.
    ///
    /// Returns [`Errno::ENOMEM`] when [`MAX_TIMERS`] are already armed.
    pub fn set_timer(&mut self, deadline: Instant) -> Result<TimerId, Errno> {
        if self.timers.len() >= MAX_TIMERS {
            return Err(Errno::ENOMEM);
        }
        let id = TimerId(self.next_timer_id);
        self.next_timer_id = self.next_timer_id.wrapping_add(1);
        self.timers.push(Timer { id, deadline });
        Ok(id)
    }

    /// Cancel an armed timer. Returns whether it was found.
    pub fn cancel_timer(&mut self, id: TimerId) -> bool {
        match self.timers.iter().position(|timer| timer.id == id) {
            Some(index) => {
                self.timers.remove(index);
                true
            }
            None => false,
        }
    }

    /// Drain timers that expired in previous polls.
    pub fn take_expired_timers(&mut self) -> impl Iterator<Item = TimerId> + '_ {
        self.expired.drain(..)
    }

    /// Drain readiness events accumulated since the previous call.
    pub fn take_events(&mut self) -> impl Iterator<Item = Event> + '_ {
        self.events.drain(..)
    }

    /// The number of armed timers.
    #[must_use]
    pub fn timer_count(&self) -> usize {
        self.timers.len()
    }

    fn observe_hash_chains(&mut self) {
        let fresh = self.sockets.take_long_chains();
        self.counters.hash_chain_overflows = self
            .counters
            .hash_chain_overflows
            .wrapping_add(u64::try_from(fresh).unwrap_or(0));
    }

    fn refresh_events(&mut self, reap: bool) {
        let mut events: Vec<Event> = Vec::new();
        let mut dead = Vec::new();
        for (raw_id, record) in &mut self.sockets.records {
            let id = SocketId(*raw_id);
            if reap && record.app_closed && record.closed && matches!(record.kind, Kind::Tcp(_)) {
                dead.push(id);
                continue;
            }
            let levels = crate::readiness::socket_levels(record);
            let readable = levels.readable;
            let writable = levels.writable;
            let closed = levels.closed;

            if readable && !record.prev_readable {
                events.push(Event::Readable(id));
            }
            record.prev_readable = readable;
            if writable && !record.prev_writable {
                events.push(Event::Writable(id));
            }
            record.prev_writable = writable;
            if closed && !record.prev_closed {
                events.push(Event::Closed(id));
            }
            record.prev_closed = closed;
            if let Some(error) = record.error
                && record.prev_error != Some(error)
            {
                events.push(Event::Error(id, error));
                record.prev_error = Some(error);
            }
            if let Kind::Listener {
                pending, reported, ..
            } = &mut record.kind
            {
                for connection in pending.sockets().skip(*reported) {
                    events.push(Event::Accepted {
                        listener: id,
                        conn: SocketId(connection),
                    });
                }
                *reported = pending.len();
            }
        }
        for id in dead {
            self.sockets.unindex(id);
            if let Some(record) = self.sockets.records.remove(&id.0)
                && let Kind::Tcp(connection) = record.kind
                && !connection.passive
            {
                self.ports.release(connection.local_port);
            }
        }
        self.events.extend(events);
    }
}
