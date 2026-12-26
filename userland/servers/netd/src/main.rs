// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Target glue: register `net:`, serve the K30 scheme requests and drive the loopback stack.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(any(target_os = "none", test))]
mod hostname;

#[cfg(target_os = "none")]
mod program {
    use alloc::collections::{BTreeMap, BTreeSet};
    use alloc::rc::Rc;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::cell::Cell;

    use raven_abi::errno::Errno;
    use raven_abi::types::{Handle, clock};
    use raven_proto_fs::{O_RDWR, Stat};
    use raven_proto_net::IfaceRequest;
    use raven_proto_net::socket::{Call, Response, SocketRequest};
    use raven_rt::entry;
    use raven_rt::event::{EventQueue, EvqEvent, HUP, READABLE, event_create, event_signal};
    use raven_scheme::{
        CallReply, Client, Ctx, Handler, HandlerError, HandlerResult, Kernel, Opened, RtKernel,
        Server,
    };

    use crate::hostname::Hostname;
    use netd::network::{DEFAULT_WIRED_INTERFACE, LoadError, NetworkConfig, NetworkMode};
    use netd::nic::{NicMode, WLAN_CARRIER_EVENT, WLAN_CONTROL_EVENT, WLAN_EVENT, WlanWorker};
    use netd::{FilterPolicy, LoadError as FilterLoadError, Loopback, NetEvent, Netd};

    entry!(main);

    const MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];
    const OPEN_WRITE: u32 = 2;
    const WIRELESS_INTERFACE: &str = "wlan0";
    /// Doorbells kept per file (one per process that polls the shared descriptor).
    const MAX_DOORBELLS_PER_FILE: usize = 16;
    /// Upper bound for draining final reset packets after a shutdown quiesce request.
    const QUIESCE_DRAIN_MS: i64 = 500;

    struct NetHandler {
        netd: Netd<Loopback>,
        /// Readiness doorbells per open file. A file is shared by every process that holds a
        /// handle to it, so all holders are rung.
        events: BTreeMap<u64, Vec<Handle>>,
        /// Files whose level is re-checked after the next stack poll (accepted backlog).
        rearm: BTreeSet<u64>,
        nic_retry_ms: i64,
        nic_mode: NicMode,
        wired: netd::nic::Link,
        wireless: netd::nic::Link,
        printed_eth0: bool,
        release_dhcp: bool,
        release_ping: bool,
        release_unavailable: bool,
        network: Option<NetworkConfig>,
        network_ready: bool,
        network_deadline_ms: i64,
        hostname: Hostname,
        static_mode: bool,
        /// Test-only `tx-debug` counter print at the NIC reclaim decision.
        tx_debug: bool,
        /// `/etc/pf.conf` policy shared by every interface.
        pf: FilterPolicy,
    }

    fn main(args: raven_rt::Args) -> i32 {
        let now = now_ms();
        let require_nic = args.get(1) == Some("nic");
        let wlan = args.iter().any(|arg| arg == "wlan");
        let mut wlan_deferred = false;
        // Fail closed: a present but malformed ruleset stops netd instead of starting
        // unfiltered. An absent file keeps the historical no-filter behaviour.
        let loaded = match load_pf_policy() {
            Ok(policy) => policy,
            Err(error) => {
                raven_rt::console_eprintln!("netd: pf config: {error}; refusing to start");
                return 1;
            }
        };
        let pf = match loaded {
            Some(policy) => {
                raven_rt::console_println!(
                    "netd: pf loaded rules={} nat={}",
                    policy.rules(),
                    policy.nat_rules()
                );
                policy
            }
            None => {
                raven_rt::console_println!("netd: pf absent");
                FilterPolicy::disabled()
            }
        };
        let netd = Netd::with_filter(Loopback::new(MAC), MAC, now, Some(pf.clone()));
        let mut handler = NetHandler {
            netd,
            events: BTreeMap::new(),
            rearm: BTreeSet::new(),
            nic_retry_ms: now,
            nic_mode: NicMode::select(&args),
            wired: Default::default(),
            wireless: Default::default(),
            printed_eth0: false,
            release_dhcp: false,
            release_ping: false,
            release_unavailable: false,
            network: None,
            network_ready: false,
            network_deadline_ms: now.saturating_add(10_000),
            hostname: Hostname::default(),
            static_mode: false,
            tx_debug: args.iter().any(|argument| argument == "tx-debug"),
            pf,
        };
        handler.load_network(now);
        let wlan_static = handler
            .network
            .as_ref()
            .and_then(|config| config.static_config_for(WIRELESS_INTERFACE));
        let queue = match EventQueue::create() {
            Ok(queue) => queue,
            Err(error) => {
                raven_rt::console_eprintln!("netd: event queue: {}", error.description());
                return 1;
            }
        };
        let wlan = if wlan {
            match WlanWorker::start(queue, wlan_static) {
                Ok(worker) => Some(worker),
                Err(error) => {
                    raven_rt::console_eprintln!("netd: WLAN worker: {}", error.description());
                    None
                }
            }
        } else {
            None
        };
        // A `nic:` driver may register a moment after svcd launches netd. Register `net:` for
        // loopback first and retry the NIC from the main loop so a late driver never fails netd
        // or delays getty. The service manifest still waits for `scheme:nic` where available.
        if let Err(error) = handler.try_nic(now, queue)
            && require_nic
        {
            raven_rt::console_eprintln!("netd: nic: {error}; waiting for the driver");
        }
        handler.publish_and_feed(now);
        let registered = Rc::new(Cell::new(None));
        let kernel = RecordingKernel {
            inner: RtKernel,
            registered: Rc::clone(&registered),
        };
        let mut server = match Server::register_with(kernel, "net") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("netd: net: {}", error.description());
                return 1;
            }
        };
        let Some(server_handle) = registered.get() else {
            raven_rt::console_eprintln!("netd: scheme handle missing");
            return 1;
        };
        if let Err(error) = queue.add(server_handle, READABLE, 1) {
            raven_rt::console_eprintln!("netd: event add: {}", error.description());
            return 1;
        }
        raven_rt::console_println!("netd: interface lo 127.0.0.1/8");
        raven_rt::console_println!("netd: ready");
        let mut events = [EvqEvent::default(); 8];
        let mut carrier_changed = false;
        let mut wlan_changed = false;
        loop {
            let now = now_ms();
            let refresh_nic = carrier_changed
                || ((wlan.is_some() || !handler.wired.connected()) && now >= handler.nic_retry_ms);
            if refresh_nic {
                let _ = handler.try_nic(now, queue);
                if (wlan.is_some() || carrier_changed) && handler.wired.connected() {
                    handler
                        .netd
                        .set_carrier(netd::Interface::Nic, handler.wired.carrier("nic"));
                }
                handler.nic_retry_ms = now.saturating_add(1_000);
            }
            if let Some(worker) = &wlan
                && (refresh_nic || wlan_changed)
                && let Err(error) = worker.refresh(
                    &mut handler.wireless,
                    &mut handler.netd,
                    now,
                    Some(handler.pf.clone()),
                    queue,
                )
                && !wlan_deferred
            {
                raven_rt::console_eprintln!("netd: WLAN deferred: {error}");
                wlan_deferred = true;
            }
            let ready = handler.netd.poll(now);
            handler.signal_events(&ready);
            handler.publish_and_feed(now);
            for line in handler.netd.take_filter_log() {
                raven_rt::console_println!("{line}");
            }
            // No stack timer pending: block on the scheme-server source and its client events.
            // The one-second cap is only a safety net for a missed wakeup, not a heartbeat.
            let timeout_ns = handler
                .netd
                .next_poll_delay_ms(now)
                .into_iter()
                .chain(handler.wired.retry(now))
                .chain(handler.wireless.retry(now))
                .min()
                .map(|ms| ms.clamp(1, 1000).saturating_mul(1_000_000))
                .unwrap_or(1_000_000_000);
            let count = queue.wait(&mut events, timeout_ns).unwrap_or(0);
            carrier_changed = events[..count]
                .iter()
                .any(|e| e.cookie == netd::nic::CARRIER_EVENT);
            wlan_changed = events[..count]
                .iter()
                .any(|e| matches!(e.cookie, WLAN_CARRIER_EVENT | WLAN_CONTROL_EVENT));
            for event in events[..count].iter().filter(|e| e.events & HUP != 0) {
                let interface = match event.cookie {
                    2 => {
                        handler.wired.disconnect();
                        netd::Interface::Nic
                    }
                    WLAN_EVENT => {
                        if let Some(worker) = &wlan {
                            worker.provider_exited();
                        }
                        handler.wireless.disconnect();
                        netd::Interface::Wlan
                    }
                    _ => continue,
                };
                handler.netd.set_carrier(interface, false);
                handler.nic_retry_ms = 0;
            }
            // A NIC-only wake needs a stack poll. RECV would block waiting
            // for a client that may itself be waiting on the arriving frame.
            if carrier_changed
                || !events[..count]
                    .iter()
                    .any(|event| event.cookie == 1 && event.events & READABLE != 0)
            {
                continue;
            }
            // The scheme-server source is readable only when its queue is non-empty; the
            // blocking RECV below therefore has a request ready.
            let Some(packet) = server.poll(None) else {
                continue;
            };
            handler.netd.begin_dispatch(now_ms());
            let _ = server.dispatch(packet, &mut handler);
            let now = now_ms();
            let ready = handler.netd.poll(now);
            handler.signal_events(&ready);
            handler.publish_and_feed(now);
            for line in handler.netd.take_filter_log() {
                raven_rt::console_println!("{line}");
            }
        }
    }

    /// Load `/etc/pf.conf`, retrying while the file service starts. Missing means no filter;
    /// malformed means the caller must exit without starting the stack.
    fn load_pf_policy() -> Result<Option<FilterPolicy>, String> {
        let deadline = now_ms().saturating_add(10_000);
        loop {
            match netd::load_pf() {
                Ok(Some(ruleset)) => return Ok(Some(FilterPolicy::new(ruleset))),
                Ok(None) => return Ok(None),
                Err(FilterLoadError::NotReady) if now_ms() < deadline => {
                    let _ = raven_rt::nanosleep(5_000_000);
                }
                Err(error) => return Err(error.message()),
            }
        }
    }

    impl NetHandler {
        fn try_nic(&mut self, now: i64, queue: EventQueue) -> Result<(), String> {
            if self.wired.connected() {
                return Ok(());
            }
            if !self.load_network(now) {
                return Ok(());
            }
            let static_config = self
                .network
                .as_ref()
                .and_then(|config| config.static_config_for(DEFAULT_WIRED_INTERFACE));
            let _config = self.wired.attach(
                &mut self.netd,
                now,
                (self.nic_mode, static_config),
                Some(self.pf.clone()),
                self.tx_debug,
                queue,
            )?;
            Ok(())
        }

        /// Read and validate the network drop-in once. Returns false only while the file
        /// service is still starting, so the caller can retry without attaching a wrong mode.
        fn load_network(&mut self, now: i64) -> bool {
            if self.network_ready {
                return true;
            }
            match netd::network::load() {
                Ok(Some(config)) => {
                    let wired_mode = config.mode_for(DEFAULT_WIRED_INTERFACE);
                    self.static_mode = wired_mode == NetworkMode::Static;
                    raven_rt::console_println!(
                        "netd: network config mode={} hostname={}",
                        mode_name(wired_mode),
                        config.hostname.as_deref().unwrap_or("(image default)")
                    );
                    let wireless_mode = config.mode_for(WIRELESS_INTERFACE);
                    if wireless_mode != NetworkMode::Dhcp
                        || config.interface(WIRELESS_INTERFACE).is_some()
                    {
                        raven_rt::console_println!(
                            "netd: network config {WIRELESS_INTERFACE}={}",
                            mode_name(wireless_mode)
                        );
                    }
                    self.netd.set_mptcp_default(config.mptcp);
                    self.network = Some(config);
                    self.network_ready = true;
                    true
                }
                Ok(None) => {
                    self.network_ready = true;
                    true
                }
                Err(LoadError::NotReady) => {
                    if now >= self.network_deadline_ms {
                        self.network_ready = true;
                        true
                    } else {
                        false
                    }
                }
                Err(error @ LoadError::Invalid(_)) => {
                    raven_rt::console_eprintln!(
                        "netd: network config: {}; using image default",
                        error.message()
                    );
                    self.network_ready = true;
                    true
                }
            }
        }

        fn write_hostname(bytes: &[u8]) -> Result<usize, Errno> {
            let mut file = raven_rt::fs::open("sys:/hostname", O_RDWR)?;
            file.write(bytes)
        }

        fn publish_and_feed(&mut self, now: i64) {
            if let Some(name) = self
                .network
                .as_ref()
                .and_then(|cfg| cfg.hostname.as_deref())
                && let Some(result) = self.hostname.apply(now, name, Self::write_hostname)
            {
                match result {
                    Ok(()) => raven_rt::console_println!("netd: hostname {name}"),
                    Err(error) => {
                        raven_rt::console_eprintln!("netd: sys:/hostname: {}", error.description());
                    }
                }
            }
            if !self.printed_eth0
                && let Some(config) = self.netd.published_nic()
            {
                raven_rt::console_println!(
                    "netd: interface eth0 {}.{}.{}.{}/{}",
                    config.addr[0],
                    config.addr[1],
                    config.addr[2],
                    config.addr[3],
                    config.prefix
                );
                self.printed_eth0 = true;
            }
            self.feed_dhcp();
            self.feed_ping();
        }

        fn feed_dhcp(&mut self) {
            if self.static_mode || self.release_dhcp || self.release_unavailable {
                return;
            }
            if self.netd.published_nic().is_none() {
                return;
            }
            let Some(lease) = self.netd.dhcp_lease() else {
                return;
            };
            let Some(line) = netd::release_dhcp_line(&lease) else {
                return;
            };
            if Self::write_release(&line) {
                self.release_dhcp = true;
            } else {
                self.release_unavailable = true;
            }
        }

        fn feed_ping(&mut self) {
            if self.release_ping || self.release_unavailable {
                return;
            }
            let Some(ping) = self.netd.take_release_ping() else {
                return;
            };
            let line = netd::release_ping_line(ping);
            if Self::write_release(&line) {
                self.release_ping = true;
            } else {
                self.release_unavailable = true;
            }
        }

        fn write_release(line: &str) -> bool {
            let client = Client::new();
            let Ok(handle) = client.open("nic:release", OPEN_WRITE) else {
                return false;
            };
            let written = client.write(handle, 0, line.as_bytes()).is_ok();
            let _ = client.close(handle);
            written
        }

        fn signal_events(&mut self, ready: &[NetEvent]) {
            for ready in ready {
                let socket = match ready.event {
                    raven_netcore::Event::Readable(socket)
                    | raven_netcore::Event::Writable(socket)
                    | raven_netcore::Event::Closed(socket)
                    | raven_netcore::Event::Error(socket, _) => socket,
                    raven_netcore::Event::Accepted { listener, .. } => listener,
                };
                for file in self.netd.files_for_socket(ready.interface, socket) {
                    self.ring(file);
                }
            }
            // An accept can leave a second connection in the backlog and the stack raises no new
            // edge for it. A read deliberately does not re-arm: the doorbell latch is cleared only
            // by EVQ_WAIT, so a signal after a partial read outlives the read and an inherited
            // socket sees a spurious ready later. The live query (K244) is the verdict; the edge
            // is only the wake-up.
            let touched = core::mem::take(&mut self.rearm);
            for file in touched {
                if self
                    .netd
                    .socket_readiness(file)
                    .is_ok_and(|ready| ready.readable)
                {
                    self.ring(file);
                }
            }
        }

        /// Ring every doorbell attached to `file`.
        fn ring(&self, file: u64) {
            if let Some(events) = self.events.get(&file) {
                for event in events {
                    let _ = event_signal(*event, 1);
                }
            }
        }
    }

    #[derive(Clone)]
    struct RecordingKernel {
        inner: RtKernel,
        registered: Rc<Cell<Option<Handle>>>,
    }

    impl Kernel for RecordingKernel {
        fn scheme_register(&self, name: &str) -> Result<(), Errno> {
            let handle = raven_rt::event::scheme_register_handle(name)?;
            self.registered.set(Some(handle));
            Ok(())
        }

        fn open(&self, path: &str, flags: u32) -> Result<Handle, Errno> {
            self.inner.open(path, flags)
        }

        fn read(&self, file: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
            self.inner.read(file, offset, buffer)
        }

        fn write(&self, file: Handle, offset: u64, buffer: &[u8]) -> Result<usize, Errno> {
            self.inner.write(file, offset, buffer)
        }

        fn close(&self, file: Handle) -> Result<(), Errno> {
            self.inner.close(file)
        }

        fn handle_close(&self, handle: Handle) -> Result<(), Errno> {
            self.inner.handle_close(handle)
        }

        fn dup(&self, file: Handle, rights: u32) -> Result<Handle, Errno> {
            self.inner.dup(file, rights)
        }

        fn fstat(&self, file: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
            self.inner.fstat(file, out)
        }

        fn call(&self, file: Handle, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
            self.inner.call(file, request, response)
        }

        fn recv(&self, packet: &mut [u8]) -> Result<Handle, Errno> {
            self.inner.recv(packet)
        }

        fn recv_timeout(
            &self,
            packet: &mut [u8],
            timeout_ms: u64,
        ) -> Result<Option<Handle>, Errno> {
            self.inner.recv_timeout(packet, timeout_ms)
        }

        fn send(&self, request: Handle, packet: &[u8]) -> Result<(), Errno> {
            self.inner.send(request, packet)
        }

        fn send_attach(
            &self,
            request: Handle,
            packet: &[u8],
            attachments: &[raven_scheme::Attachment],
        ) -> Result<(), Errno> {
            self.inner.send_attach(request, packet, attachments)
        }
    }

    impl NetHandler {
        fn is_control_quiesce(&self, file: u64, request: &[u8]) -> bool {
            self.netd.socket_id(file).is_none()
                && self.netd.socket_interface(file).is_none()
                && matches!(IfaceRequest::decode(request), Ok(IfaceRequest::Quiesce))
        }

        /// Give the NIC driver a bounded window to consume reset frames queued by quiesce.
        fn drain_quiesce_tx(&mut self) {
            let deadline = now_ms().saturating_add(QUIESCE_DRAIN_MS);
            while !self.netd.tx_idle() && now_ms() < deadline {
                let ready = self.netd.poll(now_ms());
                self.signal_events(&ready);
                let _ = raven_rt::nanosleep(1_000_000);
            }
        }
    }

    impl Handler for NetHandler {
        fn open(
            &mut self,
            path: &str,
            _flags: u32,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            let full = if path.is_empty() {
                alloc::string::String::from("net:")
            } else {
                alloc::format!("net:{path}")
            };
            self.netd
                .open(&full)
                .map(Opened::File)
                .map_err(HandlerError::Errno)
        }

        fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            self.netd
                .read(file, offset, buffer)
                .map_err(HandlerError::Errno)
        }

        fn write(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
            self.netd
                .write(file, offset, buffer)
                .map_err(HandlerError::Errno)
        }

        fn read_with(
            &mut self,
            file: u64,
            offset: u64,
            buffer: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<usize> {
            let count = self.read(file, offset, buffer)?;
            let _ = raven_rt::observe::net_account(ctx.request, count, 0);
            Ok(count)
        }

        fn write_with(
            &mut self,
            file: u64,
            offset: u64,
            buffer: &[u8],
            ctx: &Ctx,
        ) -> HandlerResult<usize> {
            let count = self.write(file, offset, buffer)?;
            let _ = raven_rt::observe::net_account(ctx.request, 0, count);
            Ok(count)
        }

        fn call_with(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<CallReply> {
            let reply = self.call_attach(file, request, response)?;
            // Interface-control messages have their own codec and do not transfer app payload.
            if self.netd.socket_interface(file).is_some()
                && let Some(data) = response.get(..reply.written)
                && let Some((rx, tx)) = netd::account::typed_payload(request, data)
            {
                let _ = raven_rt::observe::net_account(ctx.request, rx, tx);
            }
            Ok(reply)
        }

        fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
            if let Ok(SocketRequest::Call(Call::Accept)) = SocketRequest::decode(request) {
                self.rearm.insert(file);
            }
            let quiesce = self.is_control_quiesce(file, request);
            let written = self
                .netd
                .call(file, request, response)
                .map_err(HandlerError::Errno)?;
            if quiesce {
                self.drain_quiesce_tx();
            }
            Ok(written)
        }

        fn call_attach(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
        ) -> HandlerResult<CallReply> {
            if let Ok(SocketRequest::Call(Call::Event)) = SocketRequest::decode(request) {
                if self.netd.socket_id(file).is_none() && self.netd.socket_interface(file).is_none()
                {
                    return Err(HandlerError::Errno(Errno::EINVAL));
                }
                let event = event_create().map_err(HandlerError::Errno)?;
                // The transition that made the socket ready may have happened before this
                // doorbell existed (an accepted socket is opened after its data arrived; an
                // inherited descriptor is polled long after). The live query is the truth, not
                // the edge: ring now if there is something to collect.
                if self
                    .netd
                    .socket_readiness(file)
                    .is_ok_and(|ready| ready.readable || ready.writable)
                {
                    let _ = event_signal(event, 1);
                }
                let doorbells = self.events.entry(file).or_default();
                if doorbells.len() >= MAX_DOORBELLS_PER_FILE {
                    // Bounded: drop the oldest. Its holder keeps a valid but silent handle.
                    let oldest = doorbells.remove(0);
                    let _ = raven_rt::handle_close(oldest);
                }
                doorbells.push(event);
                let mut data = [0u8; 6];
                Response::Ok
                    .encode(&mut data)
                    .map_err(|_| HandlerError::Errno(Errno::E2BIG))?;
                let mut reply = CallReply::with_data(&data)?;
                // This single-threaded handler owns the source until
                // eviction or last close, including across this SEND.
                reply.attach_retained(event, 0)?;
                return Ok(reply);
            }
            if let Ok(SocketRequest::Call(Call::Accept)) = SocketRequest::decode(request) {
                self.rearm.insert(file);
            }
            let quiesce = self.is_control_quiesce(file, request);
            let written = self
                .netd
                .call(file, request, response)
                .map_err(HandlerError::Errno)?;
            if quiesce {
                self.drain_quiesce_tx();
            }
            Ok(CallReply::new(written))
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            let last = self.netd.close(file).map_err(HandlerError::Errno)?;
            if last {
                self.rearm.remove(&file);
                for event in self.events.remove(&file).unwrap_or_default() {
                    let _ = raven_rt::handle_close(event);
                }
            }
            Ok(())
        }

        fn dup(&mut self, file: u64) -> HandlerResult<u64> {
            self.netd.dup(file).map_err(HandlerError::Errno)
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            self.netd.fstat(file).map_err(HandlerError::Errno)
        }
    }

    fn now_ms() -> i64 {
        let time = raven_rt::clock_get(clock::MONOTONIC).unwrap_or_default();
        time.tv_sec
            .saturating_mul(1_000)
            .saturating_add(time.tv_nsec / 1_000_000)
    }

    fn mode_name(mode: NetworkMode) -> &'static str {
        match mode {
            NetworkMode::Dhcp => "dhcp",
            NetworkMode::Static => "static",
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
