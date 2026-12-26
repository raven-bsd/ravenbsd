// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Live interface and route observation over the `net:` control channel.

/// One observed network interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceStatus {
    /// Interface name.
    pub name: String,
    /// Administrative up flag.
    pub up: bool,
    /// Carrier/link flag.
    pub link_up: bool,
    /// Loopback flag.
    pub loopback: bool,
    /// Current IPv4 address, or `0.0.0.0` before one is assigned.
    pub address: String,
    /// Prefix length.
    pub prefix: u8,
    /// MTU in bytes.
    pub mtu: u16,
    /// Hardware address formatted as colon-separated hex.
    pub mac: String,
}

impl InterfaceStatus {
    /// Human-readable interface state.
    #[must_use]
    pub fn state_text(&self) -> String {
        let mut states = Vec::new();
        if self.up {
            states.push("UP");
        }
        if self.link_up {
            states.push("LINK");
        }
        if self.loopback {
            states.push("LOOPBACK");
        }
        if states.is_empty() {
            "DOWN".to_owned()
        } else {
            states.join(" · ")
        }
    }

    /// Human-readable address/prefix, showing an unconfigured interface explicitly.
    #[must_use]
    pub fn address_text(&self) -> String {
        if self.address == "0.0.0.0" && self.prefix == 0 {
            "not configured".to_owned()
        } else {
            format!("{}/{}", self.address, self.prefix)
        }
    }
}

/// One observed route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteStatus {
    /// Destination network address.
    pub destination: String,
    /// Destination prefix length.
    pub prefix: u8,
    /// Next hop, when the route is not directly connected.
    pub gateway: Option<String>,
    /// Interface carrying the route.
    pub interface: String,
}

/// A live network snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveState {
    /// Whether the `net:` service answered.
    pub available: bool,
    /// Unavailability detail.
    pub detail: Option<String>,
    /// Observed interfaces.
    pub interfaces: Vec<InterfaceStatus>,
    /// Observed routes.
    pub routes: Vec<RouteStatus>,
}

impl LiveState {
    /// An unavailable snapshot with a user-facing explanation.
    #[must_use]
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            available: false,
            detail: Some(detail.into()),
            interfaces: Vec::new(),
            routes: Vec::new(),
        }
    }

    /// One interface by name.
    #[must_use]
    pub fn interface(&self, name: &str) -> Option<&InterfaceStatus> {
        self.interfaces.iter().find(|interface| interface.name == name)
    }
}

#[cfg(target_os = "ravenbsd")]
mod query {
    use std::vec::Vec;

    use raven_abi::types::Handle;
    use raven_proto_net::{
        Errno, IF_LINK_UP, IF_LOOPBACK, IF_UP, IfaceRequest, IfaceResponse,
    };
    use raven_scheme::Client;

    use super::{InterfaceStatus, LiveState, RouteStatus};

    const NET_CONTROL: &str = "net:";
    const READ_WRITE: u32 = 3;

    fn detail(error: Errno) -> String {
        match error {
            Errno::ENOENT => {
                String::from("network service is not running (net: is not registered)")
            }
            Errno::EACCES | Errno::EPERM => String::from("live network status requires root privileges"),
            other => format!("live network status unavailable: {}", other.description()),
        }
    }

    fn mac_text(mac: [u8; 6]) -> String {
        let mut text = String::with_capacity(17);
        for (index, byte) in mac.iter().enumerate() {
            if index > 0 {
                text.push(':');
            }
            text.push_str(&format!("{byte:02x}"));
        }
        text
    }

    fn call(
        client: &Client,
        handle: Handle,
        request: &IfaceRequest,
    ) -> Result<Vec<u8>, Errno> {
        let mut encoded = [0u8; 32];
        let length = request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
        let mut response = vec![0u8; 64 * 1024];
        let read = client.call(handle, &encoded[..length], &mut response)?;
        response.truncate(read);
        Ok(response)
    }

    pub(crate) fn read_state() -> LiveState {
        let client = Client::new();
        let handle = match client.open(NET_CONTROL, READ_WRITE) {
            Ok(handle) => handle,
            Err(error) => return LiveState::unavailable(detail(error)),
        };
        let result = (|| -> Result<LiveState, Errno> {
            let interfaces = call(&client, handle, &IfaceRequest::List)?;
            let interfaces = IfaceResponse::decode_interface_list(&interfaces)
                .map_err(|_| Errno::EPROTO)?;
            let routes = call(&client, handle, &IfaceRequest::RouteList)?;
            let routes =
                IfaceResponse::decode_route_list(&routes).map_err(|_| Errno::EPROTO)?;
            Ok(LiveState {
                available: true,
                detail: None,
                interfaces: interfaces
                    .into_iter()
                    .map(|info| InterfaceStatus {
                        name: info.name.as_str().to_owned(),
                        up: info.flags & IF_UP != 0,
                        link_up: info.flags & IF_LINK_UP != 0,
                        loopback: info.flags & IF_LOOPBACK != 0,
                        address: std::net::Ipv4Addr::from(info.addr).to_string(),
                        prefix: info.prefix,
                        mtu: info.mtu,
                        mac: mac_text(info.mac),
                    })
                    .collect(),
                routes: routes
                    .into_iter()
                    .map(|route| RouteStatus {
                        destination: std::net::Ipv4Addr::from(route.dest).to_string(),
                        prefix: route.prefix,
                        gateway: route
                            .gateway
                            .map(|gateway| std::net::Ipv4Addr::from(gateway).to_string()),
                        interface: route.iface.as_str().to_owned(),
                    })
                    .collect(),
            })
        })();
        let _ = client.close(handle);
        result.unwrap_or_else(|error| LiveState::unavailable(detail(error)))
    }
}

#[cfg(not(target_os = "ravenbsd"))]
mod query {
    use super::LiveState;

    pub(crate) fn read_state() -> LiveState {
        LiveState::unavailable("live network status requires the RavenBSD net: service")
    }
}

pub(crate) use query::read_state;
