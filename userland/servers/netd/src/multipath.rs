// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Control messages for the libc SOL_MPTCP extension. An address announcement
//! is not a negotiated subflow. Report no data paths on a fallback stream.

use crate::Interface;
use alloc::boxed::Box;
use alloc::vec::Vec;
use raven_abi::errno::Errno;
use raven_mptcp::{Address, Error, Path, PathManager};
use raven_netcore::{Device, IpAddr, Multipath, NetCore};

pub(super) type Physical = NetCore<Box<dyn Device>>;
pub(super) type Stream = Multipath<Box<dyn Device>>;
pub(super) type PathAvailability<'a> = (Interface, Option<(&'a Physical, [u8; 4])>);

/// Never derive keys or nonces from MACs or stack timer seeds.
pub(super) fn random<const N: usize>() -> Result<[u8; N], Errno> {
    let mut bytes = [0; N];
    #[cfg(target_os = "none")]
    if raven_rt::sys::getrandom_nonblock(&mut bytes)? != N {
        return Err(Errno::EAGAIN);
    }
    #[cfg(not(target_os = "none"))]
    {
        extern crate std;
        use std::io::Read;
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(|_| Errno::EIO)?;
    }
    Ok(bytes)
}

pub(super) struct Session {
    pub stream: Stream,
    links: Vec<Link>,
    pub disabled: bool,
    /// Originating listener for passive connections, including late interfaces.
    pub listener_file: Option<u64>,
}

struct Link {
    interface: Interface,
    id: u8,
    retry_ms: i64,
}

impl Session {
    pub fn owns(&self, interface: Interface, socket: raven_netcore::SocketId) -> bool {
        self.links.iter().any(|link| {
            link.interface == interface
                && self
                    .stream
                    .transport_id(u32::from(link.id))
                    .is_some_and(|id| id.0 == socket.0)
        })
    }

    pub fn new(
        stream: Stream,
        primary: Interface,
        listener_file: Option<u64>,
        disabled: bool,
    ) -> Self {
        Self {
            stream,
            links: alloc::vec![Link {
                interface: primary,
                id: 0,
                retry_ms: 0
            }],
            listener_file,
            disabled,
        }
    }

    // IDs are scoped to this connection and survive carrier loss and reordering.
    fn register(
        &mut self,
        interface: Interface,
        preferred: Option<u8>,
        paths: &PathManager,
    ) -> Option<u8> {
        if let Some(link) = self.links.iter().find(|l| l.interface == interface) {
            return Some(link.id);
        }
        if self.links.len() >= raven_mptcp::MAX_PATHS {
            return None;
        }
        let id = preferred.or_else(|| {
            (1..=u8::MAX)
                .find(|id| paths.get(*id).is_none() && !self.links.iter().any(|l| l.id == *id))
        })?;
        if self.links.iter().any(|l| l.id == id) {
            return None;
        }
        self.links.push(Link {
            interface,
            id,
            retry_ms: 0,
        });
        Some(id)
    }

    pub fn allow_join(
        &mut self,
        interface: Interface,
        core: &Physical,
        listener: raven_netcore::SocketId,
    ) {
        if let Some(id) = self.register(interface, None, &PathManager::new()) {
            let _ = core
                .backend()
                .allow_multipath_join(&mut self.stream, listener, id);
        }
    }

    pub fn service(
        &mut self,
        now: i64,
        available: &[PathAvailability<'_>],
        peer: ([u8; 4], u16),
        paths: &PathManager,
    ) {
        if self.stream.service().is_err() || self.stream.is_fallback() {
            return;
        }
        let live = |interface| {
            available
                .iter()
                .find(|(i, _)| *i == interface)
                .and_then(|(_, link)| *link)
        };
        let explicit = |addr| {
            paths
                .paths()
                .iter()
                .find(|p| p.address == Address::V4(addr) && p.port.is_none())
        };
        if !self.disabled && self.listener_file.is_none() {
            for &(interface, link) in available {
                if let Some((_, addr)) = link {
                    self.register(interface, explicit(addr).map(|p| p.address_id), paths);
                }
            }
        }
        let primary_up = live(self.links[0].interface).is_some();
        for link in &mut self.links {
            let current = live(link.interface);
            let id = u32::from(link.id);
            let _ = self.stream.set_path_available(id, current.is_some());
            let Some((core, addr)) = current else {
                continue;
            };
            let destination = if self.listener_file.is_none() && id != 0 {
                let (target, changed) =
                    core.backend()
                        .multipath_destination(&mut self.stream, id, peer);
                if changed {
                    link.retry_ms = now;
                }
                target
            } else {
                peer
            };
            if self.stream.transport_id(id).is_some() {
                continue;
            }
            // A passive peer's ephemeral source port is not a listener.
            if self.listener_file.is_some() {
                if primary_up && id != 0 {
                    let _ = self.stream.announce_join(link.id);
                }
                continue;
            }
            if self.disabled || now < link.retry_ms {
                continue;
            }
            link.retry_ms = now.saturating_add(5_000);
            let backup = id != 0 && explicit(addr).is_none_or(|p| p.backup);
            if let Ok(nonce) = random()
                && core
                    .backend()
                    .join_multipath(
                        &mut self.stream,
                        destination,
                        link.id,
                        u32::from_ne_bytes(nonce),
                        backup,
                    )
                    .is_ok()
                && id != 0
                && !backup
            {
                self.stream.set_aggregation(true);
            }
        }
    }
}

fn report(stream: &Stream, op: u8, out: &mut [u8]) -> Result<usize, Errno> {
    let flows = stream.subflows();
    let len = if op == 15 { 12 } else { 16 * flows.len() };
    let bytes = out.get_mut(..4 + len).ok_or(Errno::E2BIG)?;
    bytes.fill(0);
    bytes[0] = if op == 15 { 8 } else { 9 };
    bytes[2..4].copy_from_slice(&(len as u16).to_le_bytes());
    if op == 15 {
        bytes[4] = u8::from(!flows.is_empty());
        bytes[8..12].copy_from_slice(&(flows.len() as u32).to_le_bytes());
        bytes[12..16].copy_from_slice(&stream.active().unwrap_or_default().to_le_bytes());
    } else {
        for (flow, row) in flows.iter().zip(bytes[4..].chunks_exact_mut(16)) {
            let (IpAddr::V4(local), IpAddr::V4(remote)) = (flow.local, flow.remote) else {
                return Err(Errno::EAFNOSUPPORT);
            };
            row[0] = flow.subflow_id as u8;
            row[1] = u8::from(flow.backup);
            row[4..8].copy_from_slice(&local.octets());
            row[8..12].copy_from_slice(&remote.octets());
            row[12..14].copy_from_slice(&flow.local_port.to_be_bytes());
            row[14..16].copy_from_slice(&flow.remote_port.to_be_bytes());
        }
    }
    Ok(bytes.len())
}

pub(super) fn control(
    paths: Option<&mut PathManager>,
    session: Option<&mut Session>,
    op: u8,
    data: &[u8],
    out: &mut [u8],
) -> Result<usize, Errno> {
    if out.len() < 2 {
        return Err(Errno::E2BIG);
    }
    if let Some(session) = session.as_ref()
        && matches!(op, 15 | 16)
        && data.is_empty()
    {
        return report(&session.stream, op, out);
    }
    let result = paths
        .ok_or(Errno::ENOPROTOOPT)
        .and_then(|paths| match (op, data) {
            (12 | 14, [2, id, flags @ 0..=1, 0, a, b, c, d, hi, lo, _, _]) if *id != 0 => {
                let addr = Address::V4([*a, *b, *c, *d]);
                let port = u16::from_be_bytes([*hi, *lo]);
                let mut path = Path::new(*id, addr, (port != 0).then_some(port));
                path.backup = *flags == 1;
                if op == 12 {
                    paths.announce(path).map_err(|error| match error {
                        Error::Duplicate => Errno::EEXIST,
                        _ => Errno::ENOSPC,
                    })?;
                } else {
                    let old = paths.get(*id).ok_or(Errno::ENOENT)?;
                    if old.address != addr || old.port != path.port {
                        return Err(Errno::EINVAL);
                    }
                    paths
                        .set_backup(*id, path.backup)
                        .map_err(|_| Errno::ENOENT)?;
                }
                if let Some(session) = session
                    && let Some(flow) = session.stream.subflows().into_iter().find(|flow| {
                        flow.subflow_id != 0
                            && matches!(flow.local,IpAddr::V4(ip) if ip.octets()==[*a,*b,*c,*d])
                            && port == 0
                    })
                {
                    session.stream.set_backup(flow.subflow_id, path.backup)?;
                    session.stream.set_aggregation(!path.backup);
                    paths
                        .set_subflow(*id, Some(flow.subflow_id))
                        .map_err(|_| Errno::ENOENT)?;
                }
                Ok(&[0u8, 0][..])
            }
            (13, [id]) => {
                let path = paths.remove(*id).map_err(|_| Errno::ENOENT)?;
                if let Some(session) = session
                    && let Some(flow) = path.subflow
                {
                    session.disabled = true;
                    session.stream.remove_path(flow)?;
                }
                Ok(&[0, 0][..])
            }
            (15, []) => Ok(&[8, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..]),
            (16, []) => Ok(&[9, 0, 0, 0][..]),
            _ => Err(Errno::EINVAL),
        });
    let error;
    let bytes = match result {
        Ok(bytes) => bytes,
        Err(errno) => {
            let [lo, hi] = errno.0.to_le_bytes();
            error = [6, 0, lo, hi];
            &error
        }
    };
    out.get_mut(..bytes.len())
        .ok_or(Errno::E2BIG)?
        .copy_from_slice(bytes);
    Ok(bytes.len())
}
