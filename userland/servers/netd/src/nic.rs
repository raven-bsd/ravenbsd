// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Target-only adapter from the persistent `nic:` frame service to [`raven_tcpip::Device`].
//!
//! The driver owns the virtio queues and exposes a B39 shared ring: `nic:info` describes the DMA
//! window, `nic:ring` returns the mapping attachment, and `nic:start` arms the pump. This module
//! maps that window, drains the RX ring and fills the TX ring without a per-device thread.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_netcore::{ChecksumOffload, Device, DeviceCaps, Instant, Medium, TxError};
use raven_proto_net::ring::{
    BUFFER_SIZE, DESC_FIRST, DESC_LAST, Desc, Ring, RingConsumer, RingHeader, RingLayout,
    RingProducer,
};
use raven_rt::event::{EventQueue, HUP, SIGNALED, event_create, event_signal};
use raven_rt::sync::Mutex;
use raven_rt::thread::{self, Thread};
use raven_scheme::Client;
use virtio_net::{ControlInfo, MAX_FRAME_LEN, RING_RX_BUFFERS, frame_desc};

use crate::network::StaticConfig;
use crate::port::{Doorbell, Port};
use crate::wlan::WlanControl;
use crate::{FilterPolicy, Interface, Loopback, Netd, NicConfig};

/// Address QEMU user-mode assigns to the guest.
pub const GUEST_ADDR: [u8; 4] = [10, 0, 2, 15];
/// Address QEMU user-mode uses for the gateway/host alias.
pub const GATEWAY_ADDR: [u8; 4] = [10, 0, 2, 2];
/// Prefix length of the QEMU user-mode network.
pub const GUEST_PREFIX: u8 = 24;

const OPEN_READ: u32 = 1;
const OPEN_WRITE: u32 = 2;
/// Wireless provider lifetime and receive events.
pub const WLAN_EVENT: u64 = 3;
/// A separate carrier wake needs one fresh status read, even with no RX traffic.
pub const CARRIER_EVENT: u64 = 4;
/// Wake to check wireless carrier on the control worker.
pub const WLAN_CARRIER_EVENT: u64 = 5;
/// The control worker published a result.
pub const WLAN_CONTROL_EVENT: u64 = 6;

const WLAN_NAME: &str = "wlan";
const WLAN_CONTROL_STACK: usize = 96 * 1024;

enum WlanRequest {
    Attach {
        queue: EventQueue,
        static_config: Option<StaticConfig>,
    },
    Carrier { mac: [u8; 6], mtu: u16 },
}

enum WlanResult {
    Attached(Box<NicDevice>, NicConfig, bool, Vec<[u8; 4]>),
    Carrier(bool),
}

static WLAN_CONTROL: Mutex<WlanControl<WlanRequest, Result<WlanResult, String>>> =
    Mutex::new(WlanControl::new());
static WLAN_WAKE: AtomicU32 = AtomicU32::new(0);

/// Keep all WLAN provider calls off the packet and socket thread.
pub struct WlanWorker {
    _thread: Thread,
    static_config: Option<StaticConfig>,
}

impl WlanWorker {
    /// Register the completion event and start the process-lifetime worker.
    pub fn start(queue: EventQueue, static_config: Option<StaticConfig>) -> Result<Self, Errno> {
        let ready = event_create()?;
        let result = queue
            .add(ready, SIGNALED, WLAN_CONTROL_EVENT)
            .and_then(|()| thread::spawn(wlan_worker, ready.0 as usize, WLAN_CONTROL_STACK));
        if result.is_err() {
            let _ = raven_rt::handle_close(ready);
        }
        result.map(|thread| Self {
            _thread: thread,
            static_config,
        })
    }

    /// Discard work for a provider that sent HUP, including a queued attachment.
    pub fn provider_exited(&self) {
        WLAN_CONTROL.lock().invalidate();
    }

    /// Apply a completed result or submit one request. The main thread owns the socket core.
    pub fn refresh(
        &self,
        link: &mut Link,
        netd: &mut Netd<Loopback>,
        now: i64,
        filter: Option<FilterPolicy>,
        queue: EventQueue,
    ) -> Result<(), String> {
        let result = WLAN_CONTROL.lock().take_result();
        if let Some((current, result)) = result {
            if !current {
                return Ok(());
            }
            match result? {
                WlanResult::Attached(device, config, notified, dns) => {
                    if let Some(port) = link.install(*device)? {
                        netd.attach_wlan(port, config, now, filter);
                    }
                    netd.set_wlan_dns(dns);
                    netd.set_carrier(Interface::Wlan, true);
                    netd.set_wlan_notifications(notified);
                }
                WlanResult::Carrier(up) => netd.set_carrier(Interface::Wlan, up),
            }
            return Ok(());
        }
        let request = link.identity().map_or(
            WlanRequest::Attach {
                queue,
                static_config: self.static_config.clone(),
            },
            |(mac, mtu)| WlanRequest::Carrier { mac, mtu },
        );
        if WLAN_CONTROL.lock().submit(request) {
            WLAN_WAKE.fetch_add(1, Ordering::Release);
            let _ = raven_rt::futex_wake(&WLAN_WAKE, 1);
        }
        Ok(())
    }
}

fn wlan_worker(ready: usize) {
    let ready = Handle(ready as u32);
    loop {
        let observed = WLAN_WAKE.load(Ordering::Acquire);
        let request = WLAN_CONTROL.lock().take_request();
        let Some(request) = request else {
            let _ = raven_rt::futex_wait(&WLAN_WAKE, observed, None);
            continue;
        };
        let result = match request {
            WlanRequest::Attach {
                queue,
                static_config,
            } => {
                let dns = static_config
                    .as_ref()
                    .map(|config| config.dns.clone())
                    .unwrap_or_default();
                open_ring(
                    WLAN_NAME,
                    NicMode::DhcpFirst,
                    static_config.as_ref(),
                    false,
                    queue,
                    WLAN_EVENT,
                )
                .map(|(device, config, notified)| {
                    WlanResult::Attached(Box::new(device), config, notified, dns)
                })
            }
            WlanRequest::Carrier { mac, mtu } => {
                Ok(WlanResult::Carrier(carrier(WLAN_NAME, mac, mtu)))
            }
        };
        WLAN_CONTROL.lock().finish(result);
        let _ = event_signal(ready, 1);
    }
}

/// How the target selects the NIC address source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NicMode {
    /// QEMU user-mode: the legacy fixed guest address plus DHCP.
    QemuUser,
    /// Platform: DHCP-first; no address is published before a validated lease.
    DhcpFirst,
}

impl NicMode {
    /// Parse the optional service mode token or `NETD_NIC_MODE` environment value.
    #[must_use]
    pub fn select(args: &raven_rt::Args) -> Self {
        let mode = args
            .iter()
            .skip(2)
            .find(|argument| *argument == "dhcp-first" || *argument == "platform")
            .or_else(|| args.env_get("NETD_NIC_MODE"));
        if matches!(mode, Some("dhcp-first") | Some("platform")) {
            Self::DhcpFirst
        } else {
            Self::QemuUser
        }
    }
}

/// A persistent interface whose driver can exit and register a fresh ring.
#[derive(Default)]
pub struct Link {
    port: Option<Port<NicDevice>>,
}

impl Link {
    /// Retire the dead owner's mapping before the next stack poll.
    pub fn disconnect(&mut self) {
        if let Some(port) = &mut self.port {
            port.disconnect();
        }
    }

    /// A disconnected interface still owns its socket core and address.
    pub fn connected(&self) -> bool {
        self.port
            .as_ref()
            .is_some_and(|p| p.ring.borrow().is_some())
    }

    /// Only a live ring with the original identity may restore a route.
    pub fn carrier(&self, name: &str) -> bool {
        self.identity()
            .is_some_and(|(mac, mtu)| carrier(name, mac, mtu))
    }

    fn identity(&self) -> Option<([u8; 6], u16)> {
        let slot = self.port.as_ref()?.ring.borrow();
        slot.as_ref().map(|device| (device.mac, device.mtu))
    }

    /// Retry a failed transmit wake, returning the next retry delay if any.
    pub fn retry(&mut self, now: i64) -> Option<u64> {
        let mut slot = self.port.as_ref()?.ring.borrow_mut();
        let device = slot.as_mut()?;
        let event = device.tx_event?;
        if device.wake.delay(now) == Some(0) {
            device.reclaim_tx();
            device
                .wake
                .service(now, !device.tx_inflight.is_empty(), || {
                    event_signal(event, 1).is_ok()
                });
        }
        device.wake.delay(now)
    }

    fn install(&mut self, device: NicDevice) -> Result<Option<Port<NicDevice>>, String> {
        if let Some(port) = &mut self.port {
            if !port.replace(device) {
                return Err("frame service identity changed".to_string());
            }
            return Ok(None);
        }
        let port = Port::new(device);
        self.port = Some(port.clone());
        Ok(Some(port))
    }
}

/// Attach the `nic:` service as the second core.
///
/// A static drop-in overrides the legacy QEMU/platform selection: the address is published
/// immediately and no DHCP client is started. DNS is kept on the state machine for resolvd.
impl Link {
    /// Attach or recover the wired interface.
    pub fn attach(
        &mut self,
        netd: &mut Netd<Loopback>,
        now_ms: i64,
        address: (NicMode, Option<StaticConfig>),
        filter: Option<FilterPolicy>,
        tx_debug: bool,
        queue: EventQueue,
    ) -> Result<NicConfig, String> {
        let (mode, static_config) = address;
        let (device, config, notified) =
            open_ring("nic", mode, static_config.as_ref(), tx_debug, queue, 2)?;
        if let Some(port) = self.install(device)? {
            netd.attach_nic_with_filter(port, config, now_ms, filter);
        }
        netd.set_carrier(Interface::Nic, true);
        netd.set_nic_notifications(notified);
        if let Some(static_config) = static_config {
            netd.set_nic_dns(static_config.dns);
        }
        Ok(config)
    }
}

fn carrier(name: &str, mac: [u8; 6], mtu: u16) -> bool {
    read_info(&Client::new(), name)
        .is_ok_and(|info| info.link && info.mac.0 == mac && info.mtu == mtu)
}

fn open_ring(
    name: &str,
    mode: NicMode,
    static_config: Option<&StaticConfig>,
    tx_debug: bool,
    queue: EventQueue,
    cookie: u64,
) -> Result<(NicDevice, NicConfig, bool), String> {
    // A DMA attachment outlives its publisher. Watch a scheme file owned by
    // that process to catch exits even between consecutive carrier samples.
    let client = Client::new();
    let monitor = client
        .open(&format!("{name}:info"), OPEN_READ)
        .map_err(|e| format!("{name}: {}", e.description()))?;
    let result = NicDevice::open(name, mode, static_config, tx_debug);
    let (mut device, config) = match result {
        Ok(r) => r,
        Err(e) => {
            let _ = client.close(monitor);
            return Err(e);
        }
    };
    device.monitor = Some((queue, monitor));
    queue
        .add(monitor, HUP, cookie)
        .map_err(|e| format!("{name}: monitor: {}", e.description()))?;
    // Older drivers only expose the shared ring. Enable each direction
    // independently and retain the polling fallback if registration fails.
    device.tx_event = client.open(&format!("{name}:tx-event"), OPEN_WRITE).ok();
    let subscribe = |path: &str, cookie| {
        let handle = client.open(&format!("{name}:{path}"), OPEN_READ).ok()?;
        if queue.add(handle, SIGNALED, cookie).is_ok() {
            Some(handle)
        } else {
            let _ = raven_rt::handle_close(handle);
            None
        }
    };
    device.rx_event = subscribe("rx-event", cookie);
    let carrier_event = if name == WLAN_NAME {
        WLAN_CARRIER_EVENT
    } else {
        CARRIER_EVENT
    };
    device.link_event = subscribe("link-event", carrier_event);
    let notified = device.rx_event.is_some();
    Ok((device, config, notified))
}

struct NicDevice {
    ring_handle: Handle,
    monitor: Option<(EventQueue, Handle)>,
    rx_event: Option<Handle>,
    link_event: Option<Handle>,
    wake: Doorbell,
    tx_event: Option<Handle>,
    window: &'static mut [u8],
    ring_offset: usize,
    ring_len: usize,
    layout: RingLayout,
    tx_free: VecDeque<usize>,
    tx_inflight: VecDeque<usize>,
    tx_cons_seen: u32,
    tx_debug: bool,
    reported_rx: bool,
    reported_tx: bool,
    reported_tx_error: bool,
    mac: [u8; 6],
    mtu: u16,
}

impl Drop for NicDevice {
    fn drop(&mut self) {
        if let Some((queue, file)) = self.monitor {
            let _ = queue.delete(file);
            // Handle close queues the provider's final CLOSE without waiting
            // on its scheme, including when a WLAN result has become stale.
            let _ = raven_rt::handle_close(file);
            for event in [self.rx_event, self.link_event].into_iter().flatten() {
                let _ = queue.delete(event);
            }
        }
        for handle in [self.tx_event, self.rx_event, self.link_event]
            .into_iter()
            .flatten()
        {
            let _ = raven_rt::handle_close(handle);
        }
        let window = core::mem::take(&mut self.window);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, window.as_ptr() as usize, window.len());
        let _ = raven_rt::handle_close(self.ring_handle);
    }
}

impl NicDevice {
    fn ring(&self) -> &[u8] {
        let start = self.ring_offset;
        let end = start + self.ring_len;
        &self.window[start..end]
    }

    fn ring_mut(&mut self) -> &mut [u8] {
        let start = self.ring_offset;
        let end = start + self.ring_len;
        &mut self.window[start..end]
    }
}

impl NicDevice {
    fn open(
        name: &str,
        mode: NicMode,
        static_config: Option<&StaticConfig>,
        tx_debug: bool,
    ) -> Result<(Self, NicConfig), String> {
        let client = Client::new();
        let info = read_info(&client, name)?;
        if !info.link {
            return Err("link is down".to_string());
        }
        let end = info
            .ring_offset
            .checked_add(info.ring_len)
            .ok_or_else(|| "ring range overflow".to_string())?;
        if end > info.dma_len {
            return Err("ring range is outside the DMA window".to_string());
        }
        let layout = RingLayout::new(info.ring_len, info.rx_count, info.tx_count)
            .map_err(|error| format!("ring layout: {error}"))?;
        if layout.buffer_count() <= RING_RX_BUFFERS {
            return Err("ring pool has no TX buffers".to_string());
        }
        let mut tx_free = VecDeque::new();
        // Page-aligned pools can have a spare buffer, but it does not add
        // another descriptor. Older rings can have fewer buffers than slots.
        let end = layout
            .buffer_count()
            .min(RING_RX_BUFFERS + usize::from(info.tx_count));
        for index in RING_RX_BUFFERS..end {
            tx_free.push_back(index);
        }
        let ring_handle = client
            .open(&format!("{name}:ring"), OPEN_READ)
            .map_err(|error| format!("open {name}:ring: {}", error.description()))?;
        // A hosted WLAN may attach an ordinary memory object instead of DMA.
        let map_ring = if name == "wlan" {
            raven_rt::sys::map_shared_ring
        } else {
            raven_rt::map_mmio_mut
        };
        let window = map_ring(ring_handle, info.dma_len).map_err(|error| {
            let _ = raven_rt::handle_close(ring_handle);
            format!("map nic ring: {}", error.description())
        })?;
        let config = match static_config {
            Some(static_config) => NicConfig::static_config(
                info.mac.0,
                info.mtu,
                static_config.addr,
                static_config.prefix,
                static_config.gateway,
            ),
            None => match mode {
                NicMode::QemuUser => NicConfig::qemu(info.mac.0, info.mtu),
                NicMode::DhcpFirst => NicConfig::platform(info.mac.0, info.mtu),
            },
        };
        let mut device = Self {
            ring_handle,
            monitor: None,
            rx_event: None,
            link_event: None,
            wake: Doorbell::default(),
            tx_event: None,
            window,
            ring_offset: info.ring_offset,
            ring_len: info.ring_len,
            layout,
            tx_free,
            tx_inflight: VecDeque::new(),
            tx_cons_seen: 0,
            tx_debug,
            reported_rx: false,
            reported_tx: false,
            reported_tx_error: false,
            mac: info.mac.0,
            mtu: info.mtu,
        };
        let header = RingHeader::read_from(device.ring())
            .map_err(|error| format!("ring header: {error}"))?;
        if header.rx_count != info.rx_count || header.tx_count != info.tx_count {
            return Err("ring header counts differ from nic:info".to_string());
        }
        device.tx_cons_seen = header.tx_cons;
        write_control(&client, &format!("{name}:start"))?;
        raven_rt::console_println!(
            "netd: {name} ring mapped and started rx={} tx={}",
            info.rx_count,
            info.tx_count
        );
        Ok((device, config))
    }

    fn reclaim_tx(&mut self) {
        let Ok(header) = RingHeader::read_from(self.ring()) else {
            return;
        };
        let mut pending = header.tx_cons.wrapping_sub(self.tx_cons_seen) as usize;
        while pending > 0 {
            let Some(index) = self.tx_inflight.pop_front() else {
                // The driver consumed entries this producer does not know about; resynchronise.
                self.tx_cons_seen = header.tx_cons;
                return;
            };
            self.tx_free.push_back(index);
            self.tx_cons_seen = self.tx_cons_seen.wrapping_add(1);
            pending -= 1;
        }
    }
}

impl Device for NicDevice {
    fn tx_idle(&mut self) -> bool {
        self.reclaim_tx();
        self.tx_inflight.is_empty()
    }

    fn capabilities(&self) -> DeviceCaps {
        DeviceCaps {
            medium: Medium::Ethernet,
            mtu: usize::from(self.mtu).saturating_add(14).min(MAX_FRAME_LEN),
            hardware_addr: Some(self.mac),
            checksum_offload: ChecksumOffload::None,
        }
    }

    fn receive(&mut self, _now: Instant, consume: &mut dyn FnMut(&[u8])) -> bool {
        let mut delivered = false;
        for _ in 0..self.layout.rx_count() {
            let desc = {
                let layout = self.layout;
                let Ok(consumer) = RingConsumer::new(self.ring_mut(), layout, Ring::Rx) else {
                    break;
                };
                let Some(desc) = consumer.peek() else {
                    break;
                };
                desc
            };
            let mut frame = [0u8; MAX_FRAME_LEN];
            let mut length = 0usize;
            if let Some(bytes) = frame_desc(self.ring(), &self.layout, desc)
                && bytes.len() <= MAX_FRAME_LEN
            {
                frame[..bytes.len()].copy_from_slice(bytes);
                length = bytes.len();
            }
            let layout = self.layout;
            if let Ok(mut consumer) = RingConsumer::new(self.ring_mut(), layout, Ring::Rx) {
                let _ = consumer.pop();
            }
            if length > 0 {
                if !self.reported_rx {
                    raven_rt::console_println!("netd: first RX consumed len={length}");
                    self.reported_rx = true;
                }
                consume(&frame[..length]);
                delivered = true;
            }
        }
        delivered
    }

    fn transmit(
        &mut self,
        now: Instant,
        len: usize,
        fill: &mut dyn FnMut(&mut [u8]),
    ) -> Result<(), TxError> {
        if len > self.capabilities().mtu || len > BUFFER_SIZE {
            return Err(TxError::TooLong);
        }
        self.reclaim_tx();
        let Some(index) = self.tx_free.pop_front() else {
            if !self.reported_tx_error {
                raven_rt::console_eprintln!("netd: TX buffers exhausted");
                self.reported_tx_error = true;
            }
            if self.tx_debug {
                let tx_cons = RingHeader::read_from(self.ring())
                    .map(|header| header.tx_cons)
                    .unwrap_or(0);
                raven_rt::console_println!(
                    "netd: tx-debug free={} inflight={} cons_seen={} tx_cons={}",
                    self.tx_free.len(),
                    self.tx_inflight.len(),
                    self.tx_cons_seen,
                    tx_cons
                );
            }
            return Err(TxError::Busy);
        };
        let Some(offset) = self.layout.buffer_offset(index) else {
            return Err(TxError::TooLong);
        };
        let Some(end) = offset.checked_add(len) else {
            return Err(TxError::TooLong);
        };
        let Some(buffer) = self.ring_mut().get_mut(offset..end) else {
            return Err(TxError::TooLong);
        };
        fill(buffer);
        let descriptor = Desc::new(offset as u64, len as u32, DESC_FIRST | DESC_LAST);
        let layout = self.layout;
        let pushed = match RingProducer::new(self.ring_mut(), layout, Ring::Tx) {
            Ok(mut producer) => producer.push(descriptor),
            Err(_) => {
                self.tx_free.push_front(index);
                if !self.reported_tx_error {
                    raven_rt::console_eprintln!("netd: TX ring layout rejected");
                    self.reported_tx_error = true;
                }
                return Err(TxError::Down);
            }
        };
        match pushed {
            Ok(()) => {
                self.tx_inflight.push_back(index);
                // The descriptor is already published; a lost wake must not
                // cause a second transmission. The host has a bounded retry.
                if let Some(event) = self.tx_event {
                    self.wake
                        .published(now.as_millis(), event_signal(event, 1).is_ok());
                }
                if !self.reported_tx {
                    raven_rt::console_println!("netd: first TX published len={len}");
                    self.reported_tx = true;
                }
                if self.tx_debug {
                    let tx_cons = RingHeader::read_from(self.ring())
                        .map(|header| header.tx_cons)
                        .unwrap_or(0);
                    raven_rt::console_println!(
                        "netd: tx-debug send len={} free={} inflight={} cons_seen={} tx_cons={}",
                        len,
                        self.tx_free.len(),
                        self.tx_inflight.len(),
                        self.tx_cons_seen,
                        tx_cons
                    );
                }
                Ok(())
            }
            Err(_) => {
                self.tx_free.push_front(index);
                if !self.reported_tx_error {
                    raven_rt::console_eprintln!("netd: TX ring full");
                    self.reported_tx_error = true;
                }
                Err(TxError::Busy)
            }
        }
    }
}

fn read_info(client: &Client, name: &str) -> Result<ControlInfo, String> {
    let handle = client
        .open(&format!("{name}:info"), OPEN_READ)
        .map_err(|error| format!("open {name}:info: {}", error.description()))?;
    let mut data = [0u8; 256];
    let length = client
        .read(handle, 0, &mut data)
        .map_err(|error| format!("read {name}:info: {}", error.description()));
    let _ = client.close(handle);
    let length = length?;
    let text = core::str::from_utf8(
        data.get(..length)
            .ok_or_else(|| "short nic:info".to_string())?,
    )
    .map_err(|_| "nic:info is not UTF-8".to_string())?;
    ControlInfo::decode(text).ok_or_else(|| "decode nic:info".to_string())
}

fn write_control(client: &Client, path: &str) -> Result<(), String> {
    let handle = client
        .open(path, OPEN_WRITE)
        .map_err(|error| format!("open {path}: {}", error.description()))?;
    let result = client.write(handle, 0, b"1");
    let _ = client.close(handle);
    match result {
        Ok(1) => Ok(()),
        Ok(_) => Err(format!("short write {path}")),
        Err(error) => Err(format!("write {path}: {}", error.description())),
    }
}
